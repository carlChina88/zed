use anyhow::{Context as _, Result};
use futures::AsyncReadExt as _;
use http_client::{AsyncBody, HttpClient};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

const DOCUMENT_LIFETIME: Duration = Duration::from_secs(300);
const SCHEMA_PREFIX: &str = "#/components/schemas/";
const MAX_SCHEMA_DEPTH: usize = 64;

/// The OpenAPI documents of the services behind the previewed pages.
#[derive(Default)]
pub struct ApiDocs {
    documents: futures::lock::Mutex<HashMap<Url, (Instant, Arc<Value>)>>,
}

impl ApiDocs {
    /// Describes the parameters and bodies of a request, or returns an empty
    /// object when no document covers it.
    pub async fn describe(
        &self,
        client: &Arc<dyn HttpClient>,
        base: &Url,
        path: &str,
        method: &str,
        status: &str,
    ) -> Result<Value> {
        let description = self
            .find(client, base, path, |document, service, prefix| {
                describe_operation(document, service, prefix, path, method, status)
            })
            .await?;
        Ok(description.unwrap_or_else(|| json!({})))
    }

    /// What the documents call a request.
    pub async fn name(
        &self,
        client: &Arc<dyn HttpClient>,
        base: &Url,
        path: &str,
        method: &str,
    ) -> Result<Option<String>> {
        self.find(client, base, path, |document, _, prefix| {
            operation_name(document, prefix, path, method)
        })
        .await
    }

    async fn find<T>(
        &self,
        client: &Arc<dyn HttpClient>,
        base: &Url,
        path: &str,
        read: impl Fn(&Value, &Value, &str) -> Option<T>,
    ) -> Result<Option<T>> {
        let config = self
            .document(client, base.join("v3/api-docs/swagger-config")?)
            .await?;
        for service in array(&config["urls"]) {
            let (Some(prefix), Some(document_path)) =
                (service["contextPath"].as_str(), service["url"].as_str())
            else {
                continue;
            };
            if !path.starts_with(&format!("{prefix}/"))
                || document_path != format!("{prefix}/v3/api-docs")
            {
                continue;
            }
            let document = self.document(client, base.join(document_path)?).await?;
            if let Some(found) = read(&document, service, prefix) {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    async fn document(&self, client: &Arc<dyn HttpClient>, url: Url) -> Result<Arc<Value>> {
        // Holding the lock while loading lets requests that arrive together
        // share one download.
        let mut documents = self.documents.lock().await;
        if let Some((loaded, document)) = documents.get(&url)
            && loaded.elapsed() < DOCUMENT_LIFETIME
        {
            return Ok(document.clone());
        }
        let mut response = client.get(url.as_str(), AsyncBody::empty(), true).await?;
        anyhow::ensure!(
            response.status().is_success(),
            "{url} answered with {}",
            response.status()
        );
        let mut body = Vec::new();
        response.body_mut().read_to_end(&mut body).await?;
        let document: Arc<Value> =
            Arc::new(serde_json::from_slice(&body).with_context(|| format!("parsing {url}"))?);
        documents.insert(url, (Instant::now(), document.clone()));
        Ok(document)
    }
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn object(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn note(value: &Value) -> Option<&str> {
    value["description"]
        .as_str()
        .filter(|text| !text.is_empty())
}

fn operation_name(document: &Value, prefix: &str, path: &str, method: &str) -> Option<String> {
    let operation = &find_route(&document["paths"], prefix, path, method)?[method];
    operation["summary"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| note(operation)?.lines().next())
        .map(str::to_string)
}

fn describe_operation(
    document: &Value,
    service: &Value,
    prefix: &str,
    path: &str,
    method: &str,
    status: &str,
) -> Option<Value> {
    let route = find_route(&document["paths"], prefix, path, method)?;
    let operation = &route[method];
    let schemas = &document["components"]["schemas"];

    let mut query = Map::new();
    let mut parameters = BTreeMap::new();
    for parameter in array(&route["parameters"])
        .iter()
        .chain(array(&operation["parameters"]))
    {
        let (Some(location), Some(name)) = (parameter["in"].as_str(), parameter["name"].as_str())
        else {
            continue;
        };
        let schema = &parameter["schema"];
        let description = note(parameter).or_else(|| note(schema));
        let mut field = json!({
            "name": name,
            "location": location,
            "required": parameter["required"].as_bool().unwrap_or(false),
        });
        if let Some(kind) = schema["type"].as_str() {
            field["type"] = kind.into();
        }
        if let Some(description) = description {
            field["description"] = description.into();
            if location == "query" {
                query.insert(name.to_string(), description.into());
            }
        }
        parameters.insert(format!("{location}:{name}"), field);
    }

    let responses = &operation["responses"];
    let has_status = responses[status].is_object();
    let response = if has_status {
        &responses[status]
    } else {
        &responses["default"]
    };
    let content = &response["content"];
    let response_schema = if content["application/json"].is_object() {
        &content["application/json"]["schema"]
    } else {
        &content["*/*"]["schema"]
    };
    let body_content = &operation["requestBody"]["content"];
    let request_schemas = object(body_content)
        .filter(|(_, media)| media["schema"].is_object())
        .map(|(name, media)| {
            json!({ "media": name, "schema": describe_schema(&media["schema"], schemas) })
        })
        .collect::<Vec<_>>();

    let mut result = json!({
        "query": query,
        "response": describe_schema(response_schema, schemas),
        "body": describe_schema(&body_content["application/json"]["schema"], schemas),
        "parameters": parameters.into_values().collect::<Vec<_>>(),
        "requestSchemas": request_schemas,
    });
    if response.is_object() {
        result["responseStatus"] = if has_status { status } else { "default" }.into();
    }
    if let (Some(group), Some(tag), Some(id)) = (
        service["name"].as_str(),
        operation["tags"][0].as_str(),
        operation["operationId"].as_str(),
    ) {
        result["docPath"] = json!([group, tag, id]);
    }
    Some(result)
}

/// Documents name paths with or without the service's prefix. A path with
/// placeholders only counts when no other one fits.
fn find_route<'a>(paths: &'a Value, prefix: &str, path: &str, method: &str) -> Option<&'a Value> {
    let candidates = [path, path.strip_prefix(prefix).unwrap_or(path)];
    if let Some(route) = candidates
        .iter()
        .filter_map(|path| paths.get(*path))
        .find(|route| route[method].is_object())
    {
        return Some(route);
    }
    let mut matches = object(paths).filter(|(template, route)| {
        template.contains('{')
            && route[method].is_object()
            && candidates
                .iter()
                .any(|path| matches_template(template, path))
    });
    let (_, route) = matches.next()?;
    matches.next().is_none().then_some(route)
}

fn matches_template(template: &str, path: &str) -> bool {
    template.split('/').count() == path.split('/').count()
        && template
            .split('/')
            .zip(path.split('/'))
            .all(|(part, segment)| {
                part == segment
                    || (part.starts_with('{') && part.ends_with('}') && !segment.is_empty())
            })
}

#[derive(Default)]
struct SchemaDescription {
    notes: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    types: BTreeMap<String, String>,
    properties: BTreeMap<String, BTreeSet<String>>,
    required: BTreeMap<String, BTreeSet<String>>,
}

fn describe_schema(schema: &Value, schemas: &Value) -> Value {
    let mut description = SchemaDescription::default();
    description.visit(schema, schemas, "", 0, &BTreeMap::new());
    json!({
        "notes": description.notes,
        "aliases": description.aliases,
        "types": description.types,
        "properties": description.properties,
        "required": description.required,
    })
}

impl SchemaDescription {
    fn visit(
        &mut self,
        node: &Value,
        schemas: &Value,
        path: &str,
        depth: usize,
        references: &BTreeMap<String, String>,
    ) {
        if depth >= MAX_SCHEMA_DEPTH {
            return;
        }
        if let Some(name) = node["$ref"]
            .as_str()
            .and_then(|reference| reference.strip_prefix(SCHEMA_PREFIX))
            && let Some(target) = schemas.get(name)
        {
            // A schema that contains itself points back to where it was first
            // described.
            if let Some(ancestor) = references.get(name) {
                if ancestor != path {
                    self.aliases.insert(path.to_string(), ancestor.clone());
                }
            } else {
                let mut references = references.clone();
                references.insert(name.to_string(), path.to_string());
                self.visit(target, schemas, path, depth + 1, &references);
            }
        }
        for part in array(&node["allOf"]) {
            self.visit(part, schemas, path, depth + 1, references);
        }
        if !path.is_empty()
            && let Some(note) = note(node)
        {
            self.notes.insert(path.to_string(), note.to_string());
        }
        if let Some(kind) = node["type"].as_str() {
            self.types.insert(path.to_string(), kind.to_string());
        }
        if node["required"].is_array() {
            self.required.entry(path.to_string()).or_default().extend(
                array(&node["required"])
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string),
            );
        }
        if node["properties"].is_object() {
            self.types.insert(path.to_string(), "object".to_string());
            for (name, child) in object(&node["properties"]) {
                self.properties
                    .entry(path.to_string())
                    .or_default()
                    .insert(name.clone());
                let child_path = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                self.visit(child, schemas, &child_path, depth + 1, references);
            }
        }
        if node["items"].is_object() {
            self.types.insert(path.to_string(), "array".to_string());
            self.visit(
                &node["items"],
                schemas,
                &format!("{path}[]"),
                depth + 1,
                references,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_operations() -> Result<()> {
        let document = json!({
            "paths": {
                "/items/{id}": {
                    "get": {
                        "operationId": "getItem",
                        "summary": "Item details",
                        "tags": ["items"],
                        "parameters": [
                            { "in": "query", "name": "page", "description": "Page", "schema": { "type": "integer" } }
                        ],
                        "responses": {
                            "200": { "content": { "*/*": { "schema": { "$ref": "#/components/schemas/Item" } } } }
                        }
                    }
                }
            },
            "components": { "schemas": {
                "Item": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "type": "string", "description": "Name" },
                        "children": { "type": "array", "items": { "$ref": "#/components/schemas/Item" } }
                    }
                }
            } }
        });
        assert_eq!(
            operation_name(&document, "/shop", "/shop/items/7", "get").as_deref(),
            Some("Item details")
        );
        let service = json!({ "name": "shop" });
        let description =
            describe_operation(&document, &service, "/shop", "/shop/items/7", "get", "200")
                .context("the operation was not found")?;
        assert_eq!(description["query"]["page"], "Page");
        assert_eq!(description["docPath"], json!(["shop", "items", "getItem"]));
        assert_eq!(description["response"]["notes"]["name"], "Name");
        assert_eq!(description["response"]["aliases"]["children[]"], "");
        assert_eq!(description["response"]["required"][""], json!(["name"]));
        assert!(
            describe_operation(&document, &service, "/shop", "/shop/items/7", "post", "200")
                .is_none()
        );
        Ok(())
    }
}
