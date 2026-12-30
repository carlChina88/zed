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
