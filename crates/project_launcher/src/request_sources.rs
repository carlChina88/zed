use anyhow::{Context as _, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs, io,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const INDEX_LIFETIME: Duration = Duration::from_secs(60);
const EXTENSIONS: [&str; 6] = ["vue", "js", "ts", "jsx", "tsx", "mjs"];
const MAX_USES: usize = 20;
const MAX_NAME_LENGTH: usize = 40;

/// Finds the function of a project that sends a request, what its comment says
/// and where it is used.
///
/// The place that sent a request cannot be observed while the page runs: most
/// projects await something, such as a signature, right before sending.
#[derive(Default)]
pub struct RequestSources {
    indexes: futures::lock::Mutex<HashMap<PathBuf, (Instant, Arc<Index>)>>,
}

impl RequestSources {
    pub async fn describe(
        &self,
        directory: &Path,
        path: &str,
        method: &str,
        page: &str,
    ) -> Result<Value> {
        let mut indexes = self.indexes.lock().await;
        let index = match indexes.get(directory) {
            Some((built, index)) if built.elapsed() < INDEX_LIFETIME => index.clone(),
            _ => {
                let index = Arc::new(Index::new(read_files(directory)?)?);
                indexes.insert(directory.to_path_buf(), (Instant::now(), index.clone()));
                index
            }
        };
        drop(indexes);
        Ok(index.describe(path, method, page))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    file: usize,
    line: usize,
    column: usize,
}

struct Function {
    name: String,
    comment: Option<String>,
    position: Position,
    paths: Vec<String>,
    methods: HashSet<String>,
    uses: BTreeSet<Position>,
}

struct Index {
    files: Vec<String>,
    importers: HashMap<usize, Vec<usize>>,
    functions: Vec<Function>,
}

struct Import {
    file: Option<usize>,
    /// The exported and the local name.
    names: Vec<(String, String)>,
    range: std::ops::Range<usize>,
}

struct Patterns {
    export: Regex,
    constant: Regex,
    literal: Regex,
    placeholder: Regex,
    method: Regex,
    import: Regex,
    word: Regex,
}

impl Patterns {
    fn new() -> Result<Self> {
        Ok(Self {
            export: Regex::new(r"(?m)^export\s+(?:async\s+)?(?:function|const)\s+(\w+)")?,
            constant: Regex::new(r#"(?m)^\s*(?:export\s+)?const\s+(\w+)\s*=\s*["'](/[^"']*)["']"#)?,
            literal: Regex::new(r#"(?:(\w+)\s*\+\s*)?(?:"([^"\n]+)"|'([^'\n]+)'|`([^`\n]+)`)"#)?,
            placeholder: Regex::new(r"\$\{\s*([^}]*?)\s*\}")?,
            method: Regex::new(r#"\b(get|post|put|delete|patch)(?:\s*(?:<[^(]*>)?\(|["'])"#)?,
            import: Regex::new(
                r#"(?m)^\s*(?:import|export)\s+(?:([^;"'()]*?)\s*from\s*)?["']([^"'\n]+)["']"#,
            )?,
            word: Regex::new(r"[A-Za-z_][A-Za-z0-9_]*")?,
        })
    }
}

impl Index {
    fn new(sources: Vec<(String, String)>) -> Result<Self> {
        let patterns = Patterns::new()?;
        let files: Vec<String> = sources.iter().map(|(file, _)| file.clone()).collect();
        let modules: HashMap<&str, usize> = files
            .iter()
            .enumerate()
            .map(|(index, file)| (file.as_str(), index))
            .collect();

        let mut functions = Vec::new();
        for (file, (name, text)) in sources.iter().enumerate() {
            if is_api_file(name) {
                read_functions(&patterns, file, text, &mut functions);
            }
        }
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, function) in functions.iter().enumerate() {
            by_name
                .entry(function.name.clone())
                .or_default()
                .push(index);
        }

        let mut importers: HashMap<usize, Vec<usize>> = HashMap::new();
        for (file, (name, text)) in sources.iter().enumerate() {
            let imports = read_imports(&patterns, name, text, &modules);
            let mut local_names = HashMap::new();
            for import in &imports {
                let Some(imported) = import.file else {
                    continue;
                };
                importers.entry(imported).or_default().push(file);
                for (exported, local) in &import.names {
                    let Some(candidates) = by_name.get(exported) else {
                        continue;
                    };
                    let function = candidates
                        .iter()
                        .find(|index| functions[**index].position.file == imported)
                        // A module can pass on what another one exports.
                        .or_else(|| match candidates.as_slice() {
                            [only] if is_api_file(&files[imported]) => Some(only),
                            _ => None,
                        });
                    if let Some(function) = function {
                        local_names.insert(local.as_str(), *function);
                    }
                }
            }
            if local_names.is_empty() {
                continue;
            }
            for (line, start, content) in lines(text) {
                if is_comment(content) || imports.iter().any(|it| it.range.contains(&start)) {
                    continue;
                }
                for word in patterns.word.find_iter(content) {
                    if let Some(function) = local_names.get(word.as_str()) {
                        functions[*function].uses.insert(Position {
                            file,
                            line,
                            column: content[..word.start()].chars().count() + 1,
                        });
                    }
                }
            }
        }
        Ok(Self {
            files,
            importers,
            functions,
        })
    }

    fn describe(&self, path: &str, method: &str, page: &str) -> Value {
        let mut functions = self.find(path, method);
        if functions.is_empty()
            // Gateways put the name of the service in front of the path.
            && let Some(rest) = path.get(1..).and_then(|path| path.find('/'))
        {
            functions = self.find(&path[rest + 1..], method);
        }
        let mut names: Vec<&str> = Vec::new();
        for function in &functions {
            if let Some(comment) = function.comment.as_deref()
                && !names.contains(&comment)
            {
                names.push(comment);
            }
        }
        let uses: BTreeSet<Position> = functions
            .iter()
            .flat_map(|function| function.uses.iter().copied())
            .collect();
        json!({
            // More names than that say nothing about this request.
            "name": (1..=2).contains(&names.len()).then(|| names.join(" / ")),
            "functions": functions.iter().map(|it| self.location(it.position)).collect::<Vec<_>>(),
            "uses": self
                .on_page(uses, page)
                .into_iter()
                .take(MAX_USES)
                .map(|position| self.location(position))
                .collect::<Vec<_>>(),
        })
    }

    fn find(&self, path: &str, method: &str) -> Vec<&Function> {
        let mut found: Vec<&Function> = self
            .functions
            .iter()
            .filter(|function| function.paths.iter().any(|it| it == path))
            .collect();
        if found.is_empty() {
            found = self
                .functions
                .iter()
                .filter(|function| function.paths.iter().any(|it| matches_path(it, path)))
                .collect();
        }
        if found.iter().any(|it| it.methods.contains(method)) {
            found.retain(|it| it.methods.contains(method));
        }
        found
    }

    /// Leaves out the uses that belong to other pages only.
    fn on_page(&self, uses: BTreeSet<Position>, page: &str) -> Vec<Position> {
        let page = page.trim_start_matches(['#', '/']);
        let page = page.split(['?', '#']).next().unwrap_or_default();
        let current: HashSet<String> = [
            format!("src/{page}"),
            format!("src/views/{page}"),
            format!("src/views/{page}/index"),
        ]
        .into_iter()
        .collect();
        let is_current = |file: &str| current.contains(without_extension(file));
        let all: Vec<Position> = uses.into_iter().collect();
        if page.is_empty() || !self.files.iter().any(|file| is_current(file)) {
            return all;
        }
        let mut kept: HashMap<usize, bool> = HashMap::new();
        let here: Vec<Position> = all
            .iter()
            .copied()
            .filter(|position| {
                *kept.entry(position.file).or_insert_with(|| {
                    let ancestors = self.ancestors(position.file);
                    let mut files = ancestors.iter().map(|file| self.files[*file].as_str());
                    let is_elsewhere = files
                        .clone()
                        .any(|it| it.starts_with("src/pages/") || it.starts_with("src/views/"));
                    !is_elsewhere
                        || files.any(|it| {
                            is_current(it)
                                || matches!(without_extension(it), "src/App" | "src/main")
                        })
                })
            })
            .collect();
        if here.is_empty() { all } else { here }
    }

    /// The file and all files that import it, directly or not.
    fn ancestors(&self, file: usize) -> HashSet<usize> {
        let mut seen = HashSet::from([file]);
        let mut pending = vec![file];
        while let Some(file) = pending.pop() {
            for importer in self.importers.get(&file).into_iter().flatten() {
                if seen.insert(*importer) {
                    pending.push(*importer);
                }
            }
        }
        seen
    }

    fn location(&self, position: Position) -> Value {
        json!({
            "file": self.files[position.file],
            "line": position.line,
            "column": position.column,
        })
    }
}

fn read_functions(patterns: &Patterns, file: usize, text: &str, functions: &mut Vec<Function>) {
    let constants: HashMap<&str, &str> = patterns
        .constant
        .captures_iter(text)
        .filter_map(|found| Some((found.get(1)?.as_str(), found.get(2)?.as_str())))
        .collect();
    let exports: Vec<(usize, &str)> = patterns
        .export
        .captures_iter(text)
        .filter_map(|found| Some((found.get(0)?.start(), found.get(1)?.as_str())))
        .collect();
    for (index, (start, name)) in exports.iter().enumerate() {
        let end = exports
            .get(index + 1)
            .map_or(text.len(), |(start, _)| *start);
        let body: String = text[*start..end]
            .lines()
            .filter(|line| !is_comment(line))
            .flat_map(|line| [line, "\n"])
            .collect();
        let paths = patterns
            .literal
            .captures_iter(&body)
            .filter_map(|found| {
                let literal = found.get(2).or(found.get(3)).or(found.get(4))?.as_str();
                let prefix = match found.get(1) {
                    Some(name) => constants.get(name.as_str()).copied()?,
                    None => "",
                };
                let literal =
                    patterns
                        .placeholder
                        .replace_all(literal, |found: &regex::Captures| {
                            constants.get(&found[1]).copied().unwrap_or("*").to_string()
                        });
                let path = format!("{prefix}{literal}");
                let path = path.split('?').next()?;
                if !path.contains('/') || path.contains(char::is_whitespace) {
                    return None;
                }
                let end = if path.ends_with('/') { "*" } else { "" };
                Some(format!("/{}{end}", path.trim_start_matches('/')))
            })
            .collect();
        functions.push(Function {
            name: name.to_string(),
            comment: read_comment(&text[..*start]),
            position: Position {
                file,
                line: text[..*start].matches('\n').count() + 1,
                column: 1,
            },
            paths,
            methods: patterns
                .method
                .captures_iter(&body.to_lowercase())
                .map(|found| found[1].to_string())
                .collect(),
            uses: BTreeSet::new(),
        });
    }
}

/// The first sentence of the comment right above a function.
fn read_comment(before: &str) -> Option<String> {
    let before = before.strip_suffix('\n')?;
    let mut comment = Vec::new();
    for line in before.lines().rev() {
        let line = line.trim();
        let is_block_start = line.starts_with("/*");
        if !is_comment(line) {
            break;
        }
        comment.push(
            line.trim_start_matches(['/', '*', ' '])
                .trim_end_matches(['/', '*', ' '])
                .trim_start_matches("@description")
                .trim(),
        );
        if is_block_start {
            break;
        }
    }
    let sentence = comment.into_iter().rev().find(|line| {
        line.chars().any(char::is_alphanumeric)
            && !line.starts_with(['@', '#', '-', '=', '─'])
            && !line.starts_with("eslint")
    })?;
    // Such a comment lists the values of a parameter: "Kinds: a, b".
    if let Some((_, values)) = sentence.split_once(['：', ':'])
        && values.trim_start().starts_with(|it: char| it.is_ascii())
    {
        return None;
    }
    let mut name = sentence
        .split(['。', '；', ';'])
        .next()
        .unwrap_or_default()
        .trim();
    if name.chars().count() > MAX_NAME_LENGTH {
        name = name.split(['，', ',']).next().unwrap_or_default();
    }
    for verb in ["获取", "獲取"] {
        if let Some(rest) = name.strip_prefix(verb)
            && rest.chars().count() > 2
        {
            name = rest;
        }
    }
    let name = name.strip_suffix("接口").unwrap_or(name).trim();
    (!name.is_empty()).then(|| name.chars().take(MAX_NAME_LENGTH).collect())
}

fn read_imports(
    patterns: &Patterns,
    importer: &str,
    text: &str,
    modules: &HashMap<&str, usize>,
) -> Vec<Import> {
    patterns
        .import
        .captures_iter(text)
        .filter_map(|found| {
            let names = found.get(1).map_or("", |names| names.as_str());
            let names = names
                .split_once('{')
                .and_then(|(_, names)| names.split_once('}'))
                .map_or("", |(names, _)| names);
            Some(Import {
                file: resolve_module(importer, found.get(2)?.as_str(), modules),
                names: names
                    .split(',')
                    .filter_map(|name| {
                        let mut words = name.split_whitespace();
                        let exported = words.next()?;
                        Some((
                            exported.to_string(),
                            words.last().unwrap_or(exported).to_string(),
                        ))
                    })
                    .collect(),
                range: found.get(0)?.range(),
            })
        })
        .collect()
}

fn resolve_module(importer: &str, module: &str, modules: &HashMap<&str, usize>) -> Option<usize> {
    let path = if let Some(path) = module.strip_prefix("@/") {
        Path::new("src").join(path)
    } else if module.starts_with('.') {
        Path::new(importer).parent()?.join(module)
    } else {
        return None;
    };
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => {}
        }
    }
    let path = parts.join("/");
    if let Some(file) = modules.get(path.as_str()) {
        return Some(*file);
    }
    EXTENSIONS.iter().find_map(|extension| {
        modules
            .get(format!("{path}.{extension}").as_str())
            .or_else(|| modules.get(format!("{path}/index.{extension}").as_str()))
            .copied()
    })
}

fn matches_path(pattern: &str, path: &str) -> bool {
    pattern.contains('*')
        && pattern.split('/').count() == path.split('/').count()
        // A pattern of placeholders only would match every path.
        && pattern.split('/').any(|part| !part.is_empty() && !part.contains('*'))
        && pattern
            .split('/')
            .zip(path.split('/'))
            .all(|(pattern, part)| match pattern.split_once('*') {
                Some((start, _)) => part.starts_with(start),
                None => pattern == part,
            })
}

fn is_api_file(file: &str) -> bool {
    without_extension(file).split('/').any(|part| part == "api")
}

fn without_extension(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(name, _)| name)
}

fn is_comment(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "/*", "*", "<!--"]
        .iter()
        .any(|start| line.starts_with(start))
}

/// The number, the start of the content and the content of each line.
fn lines(text: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut start = 0;
    text.split_inclusive('\n')
        .enumerate()
        .map(move |(index, line)| {
            let line_start = start;
            start += line.len();
            let indentation = line.len() - line.trim_start().len();
            (index + 1, line_start + indentation, line)
        })
}

fn read_files(directory: &Path) -> Result<Vec<(String, String)>> {
    let root = directory.join("src");
    let mut files = Vec::new();
    let mut pending = vec![root];
    while let Some(folder) = pending.pop() {
        let entries =
            fs::read_dir(&folder).with_context(|| format!("reading {}", folder.display()))?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                pending.push(path);
                continue;
            }
            let is_source = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| EXTENSIONS.contains(&extension));
            if !file_type.is_file() || !is_source {
                continue;
            }
            let text = match fs::read(&path) {
                Ok(text) => String::from_utf8_lossy(&text).into_owned(),
                // Editors replace files while saving them.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("reading {}", path.display()));
                }
            };
            let name = path.strip_prefix(directory)?.to_string_lossy().into_owned();
            files.push((name, text));
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Result<Index> {
        let files = [
            (
                "src/api/items.js",
                "const PREFIX = '/shop'\n\n// 获取商品列表。支持分页\nexport function getItems(type) {\n  return get(PREFIX + '/items', { type })\n}\n/**\n * 商品详情；带规格\n * @param id\n */\nexport const getItem = id =>\n  http.get(`${PREFIX}/items/${id}`)\n// 类型：a、b\nexport const addItem = data => http.post('shop/items', data)\n",
            ),
            (
                "src/pages/home/index.vue",
                "import {\n  getItems,\n  addItem as add,\n} from '@/api/items'\n// getItems is explained here\nconst list = await getItems('a')\n",
            ),
            (
                "src/pages/cart/index.vue",
                "import { load } from './load'\nload()\n",
            ),
            (
                "src/pages/cart/load.js",
                "import { getItems } from '../../api/items.js'\nexport const load = () => getItems('b')\n",
            ),
        ];
        Index::new(
            files
                .map(|(file, text)| (file.to_string(), text.to_string()))
                .to_vec(),
        )
    }

    #[test]
    fn names_requests_after_comments() -> Result<()> {
        let index = index()?;
        assert_eq!(index.describe("/shop/items", "get", "")["name"], "商品列表");
        assert_eq!(
            index.describe("/shop/items/7", "get", "")["name"],
            "商品详情"
        );
        assert_eq!(
            index.describe("/gateway/shop/items", "get", "")["name"],
            "商品列表"
        );
        assert_eq!(
            index.describe("/shop/items", "post", "")["name"],
            Value::Null
        );
        assert_eq!(index.describe("/shop/other", "get", "")["uses"], json!([]));
        Ok(())
    }

    #[test]
    fn finds_the_uses_of_the_page() -> Result<()> {
        let index = index()?;
        let uses = |page: &str| index.describe("/shop/items", "get", page)["uses"].clone();
        let home = json!({ "file": "src/pages/home/index.vue", "line": 6, "column": 20 });
        let cart = json!({ "file": "src/pages/cart/load.js", "line": 2, "column": 27 });
        assert_eq!(uses(""), json!([home, cart]));
        assert_eq!(uses("pages/home/index?id=1"), json!([home]));
        assert_eq!(uses("/pages/cart/index"), json!([cart]));
        Ok(())
    }
}
