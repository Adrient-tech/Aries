(function () {
  var rows = [];
  try {
    var canvas = document.createElement("canvas");
    var gl = canvas.getContext("webgl2") || canvas.getContext("webgl");
    if (gl) {
      var info = gl.getExtension("WEBGL_debug_renderer_info");
      rows.push(["WebGL", gl.getParameter(gl.VERSION)]);
      rows.push(["WebGL vendor", info ? gl.getParameter(info.UNMASKED_VENDOR_WEBGL) : gl.getParameter(gl.VENDOR)]);
      rows.push(["WebGL renderer", info ? gl.getParameter(info.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER)]);
      rows.push(["Max texture size", gl.getParameter(gl.MAX_TEXTURE_SIZE)]);
    } else rows.push(["WebGL", "not available"]);
  } catch (error) { rows.push(["WebGL", "error: " + error]); }
  function done() { ariesPage.show(ariesPage.table(rows)); }
  if (navigator.gpu && navigator.gpu.requestAdapter) {
    navigator.gpu.requestAdapter().then(function (adapter) {
      if (!adapter) { rows.push(["WebGPU", "no adapter"]); return; }
      var info = adapter.info || {};
      rows.push(["WebGPU adapter", [info.vendor, info.architecture, info.device, info.description].filter(Boolean).join(" ") || "available"]);
      rows.push(["WebGPU features", Array.from(adapter.features || []).join(", ") || "none"]);
    }).catch(function (error) { rows.push(["WebGPU", "error: " + error]); }).then(done);
  } else { rows.push(["WebGPU", "not available"]); done(); }
})();
