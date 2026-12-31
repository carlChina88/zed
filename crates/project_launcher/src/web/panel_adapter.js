// The launcher's preview page draws the phone and the debug panel together.
// Here the page itself has its own view, so this keeps only the panel, and
// leaves the phone measurable off screen because its size comes from there.
addEventListener("DOMContentLoaded", () => {
  const byId = (id) => document.getElementById(id);
  const isDesktop = !!window.initialPhone.desktop;
  if (!isDesktop) {
    const tab = document.createElement("button");
    tab.dataset.tab = "elements";
    tab.textContent = "元素";
    tab.onclick = () => selectDebugTab("elements");
    document.querySelector("#debug > .tabs").append(tab);
    const pane = document.createElement("div");
    pane.id = "elementsPane";
    pane.className = "pane";
    pane.hidden = true;
    pane.append(byId("elPanel"));
    byId("debug").append(pane);
  }
  document.body.classList.add("pc-preview");
  document.documentElement.classList.add("pc-preview-root");

  window.elOpenInspector = () => {
    setDebug(true);
    if (tab !== "elements") selectDebugTab("elements");
  };
  window.launcherPick = (on) => {
    if (on) elOpenInspector();
    if (elPicking !== on) elSetPick(on);
  };

  if (!isDesktop) {
    // The address bar is above the phone. What remains of it here is its menu.
    // The menu must stay with its backdrop, which would cover it otherwise.
    document
      .querySelector("#debug > .tabs")
      .append(document.querySelector(".routebar"), document.querySelector(".route-more-backdrop"));

    // Rows of earlier page loads stay when logs are preserved, but the errors
    // that count are those of the page being shown.
    let earlier = new WeakSet();
    const failed = () => [...requests.values()].filter(({ row }) => row.classList.contains("fail") && !earlier.has(row));
    const errorLogs = () => [...byId("logList").children].filter((row) => row.dataset.level === "error" && !earlier.has(row));
    const model = () => {
      const { plain, cutout } = devices[deviceId];
      if (plain) return "plain";
      return { island: "island", notch: "notch", punch: "hole" }[cutout] ?? "button";
    };
    let reported = "";
    const report = () => {
      const status = { action: "panel-status", errors: failed().length + errorLogs().length, model: model() };
      if (JSON.stringify(status) === reported) return;
      reported = JSON.stringify(status);
      window.webkit.messageHandlers.native.postMessage(status).catch((error) => notice(error.message));
    };
    let timer = null;
    const reportSoon = () => {
      timer ??= setTimeout(() => {
        timer = null;
        report();
      }, 100);
    };
    const receive = window.launcherCEFDebug;
    window.launcherCEFDebug = (message) => {
      if (message?.kind === "reset") {
        earlier = new WeakSet([...byId("logList").children, ...byId("reqList").children]);
      }
      receive(message);
      reportSoon();
    };
    for (const name of ["counts", "applyDevice"]) {
      const original = window[name];
      window[name] = (...args) => {
        original(...args);
        reportSoon();
      };
    }
    report();

    window.launcherShowLatestError = () => {
      const request = failed().at(-1);
      if (request) {
        selectDebugTab("network");
        select(request);
        request.row.scrollIntoView({ block: "nearest" });
      } else {
        selectDebugTab("console");
        errorLogs().at(-1)?.scrollIntoView({ block: "nearest" });
      }
    };
    window.launcherOpenAddress = (address) => {
      try {
        navigateRouteInput(address);
        return null;
      } catch (error) {
        return error.message;
      }
    };
  }

  // How many levels of a response are open is chosen once for all responses.
  const levelKey = "launcherResponseLevel";
  const levels = [
    [1, "1"],
    [2, "2"],
    [3, "3"],
    [Infinity, "全部"],
  ];
  const chosenLevel = () => levels.find(([, label]) => label === localStorage.getItem(levelKey))?.[0] ?? 2;
  const responseRoot = () => byId("respBody").querySelector(":scope > .j-tree > details");
  const openLevels = (node, count) => {
    if (count > 0) node.revealChildren();
    else node.open = false;
    for (const child of node.querySelectorAll(":scope > .j-children > details")) openLevels(child, count - 1);
  };
  const levelButtons = document.createElement("span");
  levelButtons.className = "level-buttons";
  levelButtons.append("展开层级");
  for (const [level, label] of levels) {
    const button = document.createElement("button");
    button.textContent = label;
    button.title = level === Infinity ? "全部展开" : `展开到第 ${level} 层`;
    button.onclick = () => {
      localStorage.setItem(levelKey, label);
      const root = responseRoot();
      if (root) openLevels(root, level);
      showLevel();
    };
    levelButtons.append(button);
  }
  const showLevel = () => {
    const level = chosenLevel();
    levelButtons.hidden = !responseRoot();
    levelButtons.querySelectorAll("button").forEach((button, index) => {
      button.classList.toggle("on", levels[index][0] === level);
      // Only a change of content makes the details view draw this again.
      button.textContent = levels[index][1];
    });
  };
  document.querySelector(".detail-tools").append(levelButtons);
  addEventListener("storage", showLevel);

  const renderResponse = window.renderDetailBody;
  window.renderDetailBody = () => {
    renderResponse();
    const root = responseRoot();
    // A search opens the way to its matches, which must stay open.
    if (root && !byId("detailSearch").value.trim()) openLevels(root, chosenLevel());
    showLevel();
  };
  byId("detailSearch").oninput = window.renderDetailBody;
  const receiveDetail = window.launcherDetailEvent;
  window.launcherDetailEvent = (event) => {
    if (event.type !== "toggle-all") return receiveDetail(event);
    const node = document.querySelector(`[data-detail-token="${event.token}"]`)?.parentElement;
    if (node) openLevels(node, node.open ? 0 : Infinity);
  };

  // Tells what each request is for: a name, what sets it apart from the other
  // requests to the same address, and the code that sent it.
  const outlines = new Map();
  const customNamesKey = "launcherRequestNames";
  const customNames = () => JSON.parse(localStorage.getItem(customNamesKey) ?? "{}");
  const pageParameter = /^(page|pageNo|pageNum|pageIndex|current)$/i;
  const ignoredParameter = /^(pageSize|size|limit|offset|cursor|sessionId|timestamp|time|nonce|sign|token|lat|lon|lng|latitude|longitude|_t?)$/i;
  const readParameters = (data) => {
    const parameters = Object.fromEntries(new URL(data.url).searchParams);
    try {
      const body = JSON.parse(data.body);
      if (body && !Array.isArray(body)) Object.assign(parameters, body);
    } catch {
      // Bodies in other formats have no parameters to tell apart.
    }
    return Object.entries(parameters)
      .filter(([name, value]) => !ignoredParameter.test(name) && ["string", "number", "boolean"].includes(typeof value) && value !== "")
      .map(([name, value]) => [name, String(value)]);
  };

  // An earlier response often names what a parameter only gives the number of.
  const nameInResponses = (parameter, value, endpoint) => {
    if (value.length < 5) return;
    const nameOf = (object) => {
      for (const [key, entry] of Object.entries(object)) {
        if (String(entry) !== value) continue;
        const own = object[key.replace(/(Id|Code)$/, "Name")];
        // Under the same key it is a reference, and the name is that of something else.
        const name = key.endsWith("Name") ? null : own !== entry ? own : null;
        const found = name || (key !== parameter && (object.name || object.title || object.label));
        if (typeof found === "string" && found.trim() && found !== value) return found.trim();
      }
    };
    const search = (node) => {
      if (!node || typeof node !== "object") return;
      const name = Array.isArray(node) ? null : nameOf(node);
      if (name) return name;
      for (const child of Object.values(node)) {
        const found = search(child);
        if (found) return found;
      }
    };
    for (const item of requests.values()) {
      const { response } = item.data;
      if (item.endpoint === endpoint || typeof response !== "string" || !response.includes(value)) continue;
      try {
        const found = search(JSON.parse(response));
        if (found) return found;
      } catch {
        // Not JSON, or cut off.
      }
    }
  };

  const shorten = (text, length) => (text.length > length ? `${text.slice(0, length - 1)}…` : text);
  const showOutline = (item, group) => {
    const { outline, endpoint, parameters, row } = item;
    const differs = ([name, value]) => group.some((other) => other.parameters.find(([it]) => it === name)?.[1] !== value);
    const labelled = [];
    const plain = [];
    let page = "";
    for (const [name, value] of parameters) {
      if (pageParameter.test(name)) {
        if (Number(value) > 1) page = `第 ${value} 页`;
        continue;
      }
      const label = outline.labels?.[name]?.[value];
      if (label) labelled.push([name, value, label]);
      else if (differs([name, value])) {
        item.valueNames ??= new Map();
        const found = item.valueNames.get(name) ?? nameInResponses(name, value, endpoint);
        if (found) item.valueNames.set(name, found);
        (found ? labelled : plain).push([name, value, found ? shorten(found, 16) : `${name}=${shorten(value, 14)}`]);
      }
    }
    const shown = [...labelled, ...plain].slice(0, 3);
    const names = customNames();
    // Any parameter can tell a named request apart, whether others differ or not.
    const variants = Object.keys(names).filter((key) => {
      const [address, ...conditions] = key.split("\n");
      return address === endpoint && conditions.length && conditions.every((it) => parameters.some(([name, value]) => it === `${name}=${value}`));
    });
    const variant = variants.sort((first, second) => second.length - first.length)[0];
    item.nameKeys = { all: endpoint, these: shown.length ? [endpoint, ...shown.map(([name, value]) => `${name}=${value}`)].join("\n") : null, variant };
    const details = variant ? [] : shown.map(([, , text]) => text);
    const name = names[variant] ?? names[endpoint] ?? outline.name;
    const title = [name, ...details, page].filter(Boolean).join(" · ");
    const line = row.querySelector(".api-line");
    line.querySelector(".api-title").textContent = title;
    line.querySelector(".api-title").title = `${title}\n右键可以改名`;
    item.shownParameters = details.join(" · ");
  };
  const showGroup = (endpoint) => {
    const group = [...requests.values()].filter((item) => item.outline && item.endpoint === endpoint);
    for (const item of group) showOutline(item, group);
    if (byId("filter").value.trim()) applyFilter();
  };

  const renameRequest = (item) => {
    const line = item.row.querySelector(".api-line");
    if (line.querySelector("form")) return;
    const { all, these, variant } = item.nameKeys;
    const names = customNames();
    const form = document.createElement("form");
    form.className = "api-rename";
    const input = document.createElement("input");
    input.value = names[variant] ?? names[all] ?? item.outline.name ?? "";
    input.placeholder = "这个接口的名称";
    const save = document.createElement("button");
    save.textContent = "保存";
    const reset = document.createElement("button");
    reset.type = "button";
    reset.textContent = "恢复默认";
    reset.hidden = !names[variant] && !names[all];
    const only = document.createElement("input");
    only.type = "checkbox";
    only.checked = !!variant;
    const label = document.createElement("label");
    label.append(only, `只用于「${item.shownParameters || "这组参数"}」`);
    label.hidden = !these && !variant;
    form.append(input, save, reset, label);
    const store = (change) => {
      const names = customNames();
      change(names);
      localStorage.setItem(customNamesKey, JSON.stringify(names));
      form.remove();
      showGroup(item.endpoint);
    };
    form.onsubmit = (event) => {
      event.preventDefault();
      const name = input.value.trim();
      const key = only.checked ? (variant ?? these) : all;
      store((names) => {
        if (name) names[key] = name;
        else delete names[key];
      });
    };
    reset.onclick = () => store((names) => delete names[variant ?? all]);
    form.onclick = form.oncontextmenu = (event) => event.stopPropagation();
    form.onkeydown = (event) => {
      event.stopPropagation();
      if (event.key === "Escape") form.remove();
    };
    line.append(form);
    input.focus();
    input.select();
  };

  const outlineRequest = async (row) => {
    const item = requests.get(row.dataset.id);
    if (!item || item.endpoint) return;
    const path = new URL(item.data.url).pathname;
    const method = item.data.method.toLowerCase();
    const page = String(item.data.pageRoute ?? "");
    item.endpoint = `${method} ${path}`;
    item.parameters = readParameters(item.data);
    const line = document.createElement("div");
    line.className = "api-line";
    // This stands for the first column, which would leave little room for the rest.
    const pageName = document.createElement("span");
    pageName.className = "api-page";
    pageName.textContent = row.cells[0].textContent;
    pageName.title = `发起页面\n${row.cells[0].title}`;
    line.append(pageName);
    row.cells[1].append(line);
    const key = `${item.endpoint} ${page.split("?")[0]}`;
    if (!outlines.has(key)) {
      const reply = chrome.runtime.sendNativeMessage("local.project.launcher", { action: "api-name", path, method, page });
      outlines.set(key, reply.catch(() => void outlines.delete(key)));
      // The code the answer points to changes while it is being worked on.
      setTimeout(() => outlines.delete(key), 60_000);
    }
    const outline = await outlines.get(key);
    const places = outline?.uses?.length ? outline.uses : (outline?.functions ?? []);
    if (!outline || !(outline.name || places.length || customNames()[item.endpoint])) return;
    item.outline = outline;

    const title = document.createElement("span");
    title.className = "api-title";
    title.oncontextmenu = (event) => {
      event.preventDefault();
      event.stopPropagation();
      renameRequest(item);
    };
    pageName.before(title);
    const link = ({ file, line: number, column }, text) => {
      const button = document.createElement("a");
      button.textContent = text;
      button.title = `${file}:${number}`;
      button.onclick = (event) => {
        event.stopPropagation();
        run(() => elOpenInEditor(file, number, column));
      };
      return button;
    };
    const fileName = (file) => {
      const parts = file.split("/");
      return /^index\./.test(parts.at(-1)) ? parts.slice(-2).join("/") : parts.at(-1);
    };
    if (places.length === 1) {
      const source = link(places[0], `${fileName(places[0].file)}:${places[0].line}`);
      source.className = "api-source";
      pageName.before(source);
    } else if (places.length) {
      const source = document.createElement("a");
      source.className = "api-source";
      source.textContent = `${places.length} 处调用 ▾`;
      source.title = places.map((place) => `${place.file}:${place.line}`).join("\n");
      source.onclick = (event) => {
        event.stopPropagation();
        const list = line.querySelector(".api-places");
        if (list) return list.remove();
        const choices = document.createElement("div");
        choices.className = "api-places";
        choices.append(...places.map((place) => link(place, `${place.file.replace(/^src\//, "")}:${place.line}`)));
        line.append(choices);
      };
      pageName.before(source);
    }
    showGroup(item.endpoint);
  };
  new MutationObserver((changes) => {
    // Sorting moves the rows, which counts as adding them.
    for (const { addedNodes } of changes) for (const row of addedNodes) if (row.dataset?.id) run(() => outlineRequest(row));
  }).observe(byId("reqList"), { childList: true });
  addEventListener("storage", (event) => {
    if (event.key === customNamesKey) new Set([...requests.values()].map((item) => item.endpoint)).forEach((it) => it && showGroup(it));
  });

  // The columns of the requests keep the widths they are dragged to. A list that
  // gets wider than the panel scrolls sideways.
  const table = byId("reqList").closest("table");
  table.querySelector("col").remove();
  const headers = [...table.tHead.rows[0].cells].slice(1);
  const widthsKey = "launcherRequestColumns";
  const columns = [...table.querySelectorAll("col")];
  const defaultWidths = columns.map((column) => column.style.width);
  const setColumns = (widths) => {
    // The last column takes the room that is left.
    columns.forEach((column, index) => {
      column.style.width = !widths ? defaultWidths[index] : index < columns.length - 1 ? `${widths[index]}px` : "";
    });
    table.style.minWidth = widths ? `${widths.reduce((sum, width) => sum + width, 0)}px` : "420px";
  };
  const showColumns = () => {
    const widths = JSON.parse(localStorage.getItem(widthsKey) ?? "null");
    setColumns(widths?.length === headers.length ? widths : null);
  };
  for (const [index, header] of headers.slice(0, -1).entries()) {
    const handle = document.createElement("span");
    handle.className = "column-handle";
    handle.title = "拖动调整列宽，双击恢复";
    handle.onpointerdown = (down) => {
      down.preventDefault();
      handle.setPointerCapture(down.pointerId);
      const widths = headers.map((cell) => Math.round(cell.getBoundingClientRect().width));
      widths[widths.length - 1] = Math.min(widths.at(-1), 90);
      const before = widths[index];
      handle.onpointermove = (move) => {
        widths[index] = Math.max(48, Math.round(before + move.clientX - down.clientX));
        setColumns(widths);
      };
      handle.onlostpointercapture = () => {
        if (widths[index] !== before) localStorage.setItem(widthsKey, JSON.stringify(widths));
        handle.onpointermove = handle.onlostpointercapture = null;
      };
    };
    handle.ondblclick = () => {
      localStorage.removeItem(widthsKey);
      showColumns();
    };
    header.append(handle);
  }
  addEventListener("storage", showColumns);
  showColumns();

  // The details view takes over the first style sheet of this page only.
  document.querySelector("style").append(`
    .level-buttons{display:inline-flex;align-items:center;gap:2px;white-space:nowrap;color:#5f6368}
    .level-buttons[hidden]{display:none}
    .level-buttons button{min-width:24px;padding:2px 6px!important}
    .level-buttons button.on{background:#d2e3fc!important;color:#1a73e8!important}
  `);
  const style = document.createElement("style");
  style.textContent = `
    .column-handle{position:absolute;z-index:1;top:0;right:0;bottom:0;width:9px;cursor:col-resize;touch-action:none}
    .column-handle:hover,.column-handle:active{background:linear-gradient(to left,#1a73e8 2px,transparent 2px)}
    .api-line{display:flex;flex-wrap:wrap;align-items:baseline;gap:0 10px;font:12px/1.5 -apple-system,sans-serif}
    .api-title{max-width:100%;overflow:hidden;text-overflow:ellipsis;color:#1a73e8}
    #reqList td:first-child,table:has(>#reqList) th:first-child{display:none}
    .api-page{color:#80868b}
    .api-page:not(:first-child)::before{content:"· ";margin-left:-4px}
    .api-line a{overflow:hidden;text-overflow:ellipsis;color:#80868b;cursor:pointer}
    .api-line a:hover{color:#1a73e8;text-decoration:underline}
    .api-places,.api-rename{flex:0 0 100%;min-width:0}
    .api-places a{display:block}
    .api-rename{display:flex;flex-wrap:wrap;align-items:center;gap:4px 6px;padding:4px 0;white-space:normal}
    .api-rename>input{flex:1;min-width:120px;height:26px;padding:0 6px;border:1px solid #1a73e8;border-radius:4px;font:inherit}
    .api-rename label{flex:0 0 100%;display:flex;align-items:center;gap:4px;color:#5f6368}
    .api-rename [hidden]{display:none}
    .stage{position:fixed!important;left:-4000px!important;top:0;width:600px!important;height:1000px!important;visibility:hidden;overflow:visible!important}
    .pc-preview #phone{flex:none!important;width:var(--w)!important;height:var(--h)!important}
    #split,#toggleDebug,#close{display:none!important}
    .pc-preview #debug{position:static!important;display:flex!important;flex:1 1 0!important;height:auto!important;max-height:none!important;min-height:0!important}
    .pc-preview #elementsPane #elPanel{height:auto!important}
    ${isDesktop ? "" : `
      .pc-preview #device,.pc-preview #toggleTouch{display:revert!important}
      .pc-preview #debug>.tabs{overflow:visible!important}
      .pc-preview .routebar{margin-left:auto;padding:0 4px;border:0;background:none;flex-wrap:nowrap}
      .pc-preview .routebar>:not(.route-more){display:none!important}
    `}
    @media (max-width:760px){
      .pc-preview #elementsPane .el-body{grid-template-columns:minmax(0,1fr)!important;grid-template-rows:repeat(3,minmax(0,1fr))!important}
    }
  `;
  document.head.append(style);
  setDebug(true);
});
