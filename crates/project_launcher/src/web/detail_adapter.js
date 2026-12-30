// The details view only shows a copy of what the panel holds, so opening a whole
// branch at once is left to the panel.
addEventListener(
  "click",
  (event) => {
    const summary = event.target.closest?.("#respBody summary");
    if (!event.altKey || !summary?.dataset.detailToken || event.target.closest("button")) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    window.webkit.messageHandlers.native.postMessage({
      action: "detail-event",
      type: "toggle-all",
      token: summary.dataset.detailToken,
    });
  },
  true,
);

// The page puts the response, its definition and the request side by side. In a
// narrow view only one of them has room, so there they become tabs.
addEventListener("DOMContentLoaded", () => {
  const byId = (id) => document.getElementById(id);
  const columns = [
    ["left", "响应"],
    ["schemaColumn", "Swagger"],
    ["right", "请求详情"],
  ];
  const bar = document.createElement("nav");
  bar.id = "detailTabs";
  const buttons = columns.map(([id, label]) => {
    const button = document.createElement("button");
    button.textContent = label;
    button.onclick = () => show(id);
    return button;
  });
  // These stand for controls that each update of the view replaces.
  const name = document.createElement("a");
  name.className = "detail-name";
  const link = () => byId("respName")?.querySelector("a");
  name.onclick = () => link()?.click();
  const close = document.createElement("button");
  close.className = "detail-close";
  close.textContent = "✕";
  close.title = "关闭详情（Esc）";
  close.onclick = () => byId("closeDetail")?.click();
  bar.append(...buttons, name, close);
  document.body.prepend(bar);

  const show = (shown) => {
    columns.forEach(([id], index) => {
      byId(id).classList.toggle("shown", id === shown);
      buttons[index].classList.toggle("on", id === shown);
    });
    byId(shown).querySelector(".linked-field")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  };

  const update = window.updateDetail;
  window.updateDetail = (data) => {
    update(data);
    const isRequest = !!data.info;
    buttons[0].textContent = byId("detailLabel")?.textContent ?? columns[0][1];
    buttons[1].hidden = buttons[2].hidden = !isRequest;
    if (!isRequest) show("left");
    name.textContent = byId("respName")?.textContent ?? "";
    name.title = link()?.title ?? name.textContent;
    name.classList.toggle("linked", !!link());
  };

  const style = document.createElement("style");
  style.textContent = `
    #detailTabs{display:none}
    @media (max-width:899px){
      body{grid-template-columns:minmax(0,1fr)!important;grid-template-rows:auto minmax(0,1fr)}
      body>section:not(.shown){display:none!important}
      #left,#schemaColumn{border-right:0!important}
      #left #resp>.tabs{display:none!important}
      #detailTabs{display:flex;align-items:stretch;min-width:0;height:38px;padding:0 4px 0 8px;border-bottom:1px solid #dadce0;background:#f1f3f4}
      #detailTabs button{flex:none;padding:0 12px;border:0;border-bottom:2px solid transparent;background:none;color:#5f6368;font:inherit;cursor:pointer}
      #detailTabs button[hidden]{display:none}
      #detailTabs button:hover{background:#e8eaed}
      #detailTabs button.on{border-bottom-color:#1a73e8;color:#202124}
      #detailTabs .detail-name{flex:1;min-width:0;align-self:center;padding:0 8px;overflow:hidden;text-align:right;text-overflow:ellipsis;white-space:nowrap;color:#5f6368}
      #detailTabs .detail-name.linked{color:#1a73e8;cursor:pointer}
    }
  `;
  document.head.append(style);
  show("left");
});
