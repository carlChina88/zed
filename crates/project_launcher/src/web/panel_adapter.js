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

  // The details view takes over the first style sheet of this page only.
  document.querySelector("style").append(`
    .level-buttons{display:inline-flex;align-items:center;gap:2px;white-space:nowrap;color:#5f6368}
    .level-buttons[hidden]{display:none}
    .level-buttons button{min-width:24px;padding:2px 6px!important}
    .level-buttons button.on{background:#d2e3fc!important;color:#1a73e8!important}
  `);
  const style = document.createElement("style");
  style.textContent = `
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
