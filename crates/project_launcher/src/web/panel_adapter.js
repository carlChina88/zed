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

  const style = document.createElement("style");
  style.textContent = `
    .stage{position:fixed!important;left:-4000px!important;top:0;width:600px!important;height:1000px!important;visibility:hidden;overflow:visible!important}
    .pc-preview #phone{flex:none!important;width:var(--w)!important;height:var(--h)!important}
    #split,#toggleDebug,#close{display:none!important}
    .pc-preview #debug{position:static!important;display:flex!important;flex:1 1 0!important;height:auto!important;max-height:none!important;min-height:0!important}
    .pc-preview #elementsPane #elPanel{height:auto!important}
    ${isDesktop ? "" : ".pc-preview #device,.pc-preview #toggleTouch{display:revert!important}"}
    @media (max-width:760px){
      .pc-preview #elementsPane .el-body{grid-template-columns:minmax(0,1fr)!important;grid-template-rows:repeat(3,minmax(0,1fr))!important}
    }
  `;
  document.head.append(style);
  setDebug(true);
});
