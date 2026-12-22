// Fingerprint probe: prints what bot checks read, as JSON. Evaluate it in a page
// (CDP Runtime.evaluate with returnByValue, or paste into any console) and compare
// the output of Aries against a current Chrome on the same machine.
// Used by docs/AUDIT.md section 2; no network, no side effects.
(() => {
  const nativeLike = (fn) => {
    try { return /\{\s*\[native code\]\s*\}$/.test(Function.prototype.toString.call(fn)); }
    catch (e) { return "throws:" + e.name; }
  };
  const protoKeys = (o) => Object.getOwnPropertyNames(Object.getPrototypeOf(o));
  const out = {};
  out.userAgent = navigator.userAgent;
  out.appVersion = navigator.appVersion;
  out.platform = navigator.platform;
  out.vendor = navigator.vendor;
  out.hardwareConcurrency = navigator.hardwareConcurrency;
  out.deviceMemory = navigator.deviceMemory;
  out.webdriver = navigator.webdriver;
  out.languages = navigator.languages;
  out.pluginNames = Array.from(navigator.plugins || [], (p) => p.name);
  out.mimeTypes = Array.from(navigator.mimeTypes || [], (m) => m.type);
  out.pdfViewerEnabled = navigator.pdfViewerEnabled;
  out.navigatorOwnKeys = Object.getOwnPropertyNames(navigator);
  out.navigatorProtoKeyCount = protoKeys(navigator).length;
  out.navigatorProtoKeys = protoKeys(navigator).sort();
  out.hasWindowChrome = "chrome" in window;
  out.hasSharedArrayBuffer = typeof SharedArrayBuffer;
  out.uaDataBrands = navigator.userAgentData ? navigator.userAgentData.brands : null;
  out.screen = {
    w: screen.width, h: screen.height, aw: screen.availWidth, ah: screen.availHeight,
    cd: screen.colorDepth, dpr: devicePixelRatio, iw: innerWidth, ih: innerHeight,
    ow: outerWidth, oh: outerHeight, sx: screenX, sy: screenY,
  };
  out.fnToString = {
    alert: nativeLike(window.alert),
    fetch: nativeLike(window.fetch),
    queryAll: nativeLike(document.querySelectorAll),
    getUserMediaGetter: nativeLike(Object.getOwnPropertyDescriptor(Navigator.prototype, "userAgent").get),
    toStringItself: nativeLike(Function.prototype.toString),
  };
  try { null.x; } catch (e) { out.errorStack = String(e.stack).split("\n").slice(0, 3); }
  out.errorStackTraceLimit = typeof Error.captureStackTrace;
  out.permissionsNotification = typeof Notification !== "undefined" ? Notification.permission : "absent";
  out.canvasFont = (() => {
    const c = document.createElement("canvas"); c.width = 200; c.height = 40;
    const x = c.getContext("2d"); x.font = "16px sans-serif";
    return { measureHello: x.measureText("Hello, world").width, measureW: x.measureText("W").width, measureI: x.measureText("i").width };
  })();
  out.webgl = (() => {
    try {
      const gl = document.createElement("canvas").getContext("webgl");
      if (!gl) return null;
      const ext = gl.getExtension("WEBGL_debug_renderer_info");
      return { vendor: gl.getParameter(gl.VENDOR), renderer: gl.getParameter(gl.RENDERER),
               unmasked: ext ? gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) : null,
               extensions: (gl.getSupportedExtensions() || []).length };
    } catch (e) { return "throws:" + e.name; }
  })();
  out.mediaDevices = navigator.mediaDevices ? "present" : "absent";
  out.speechVoices = typeof speechSynthesis !== "undefined" ? speechSynthesis.getVoices().length : "absent";
  out.timerResolution = (() => { const a = performance.now(); let b = a; while (b === a) b = performance.now(); return b - a; })();
  return JSON.stringify(out, null, 1);
})();
