// Runs before the launcher's page script, which wraps the functions replaced
// here and so measures the delays they add.
(() => {
  window.launcherCEFEvent = (message) => window.launcherHostPost(message);

  const latencies = { slow3g: 2000, fast3g: 562, "3g": 300, "4g": 170 };
  let profile = "none";
  window.launcherSetThrottle = (name) => {
    profile = name;
  };
  const latency = () => latencies[profile] ?? 0;

  // Requests that get a made-up answer, as a tool set them for this session.
  const mockOf = (method, url) => {
    const mocks = sessionStorage.getItem("launcherMocks");
    if (!mocks) return null;
    const { href } = new URL(url, location.href);
    return JSON.parse(mocks).find(
      (mock) => href.includes(mock.url) && (!mock.method || mock.method.toUpperCase() === method.toUpperCase()),
    );
  };
  const mockText = ({ response }) => (typeof response === "string" ? response : JSON.stringify(response ?? {}));
  const mockDelay = (mock) => new Promise((resolve) => setTimeout(resolve, mock.delay ?? 50));

  const rawFetch = window.fetch;
  window.fetch = async function (...args) {
    const [input, init] = args;
    const mock = mockOf(init?.method ?? input?.method ?? "GET", input?.url ?? input);
    if (mock) {
      await mockDelay(mock);
      return new Response(mockText(mock), {
        status: mock.status ?? 200,
        headers: { "content-type": "application/json" },
      });
    }
    if (profile === "offline") throw new TypeError("Load failed");
    if (latency()) await new Promise((resolve) => setTimeout(resolve, latency()));
    return rawFetch.apply(this, args);
  };
  const requested = new WeakMap();
  const rawOpen = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (...args) {
    requested.set(this, args);
    return rawOpen.apply(this, args);
  };
  const answer = async (request, mock, url) => {
    let aborted = false;
    request.addEventListener("abort", () => (aborted = true), { once: true });
    await mockDelay(mock);
    if (aborted) return;
    const text = mockText(mock);
    const values = {
      readyState: XMLHttpRequest.DONE,
      status: mock.status ?? 200,
      statusText: "",
      responseURL: new URL(url, location.href).href,
      responseText: text,
      response: request.responseType === "json" ? JSON.parse(text) : text,
      getAllResponseHeaders: () => "content-type: application/json\r\n",
      getResponseHeader: (name) => (name.toLowerCase() === "content-type" ? "application/json" : null),
    };
    for (const [name, value] of Object.entries(values)) {
      Object.defineProperty(request, name, { configurable: true, value });
    }
    request.dispatchEvent(new Event("readystatechange"));
    for (const type of ["load", "loadend"]) request.dispatchEvent(new ProgressEvent(type));
  };
  const rawSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.send = function (...args) {
    const [method, url] = requested.get(this) ?? [];
    const mock = method && mockOf(method, url);
    if (mock) return void answer(this, mock, url);
    if (profile === "offline") {
      setTimeout(() => {
        this.dispatchEvent(new ProgressEvent("error"));
        this.dispatchEvent(new ProgressEvent("loadend"));
      });
      return;
    }
    if (!latency()) return rawSend.apply(this, args);
    let aborted = false;
    this.addEventListener("abort", () => (aborted = true), { once: true });
    setTimeout(() => {
      if (!aborted && this.readyState === XMLHttpRequest.OPENED) rawSend.apply(this, args);
    }, latency());
  };
})();
