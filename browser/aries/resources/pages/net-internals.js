(function () {
  var c = navigator.connection || {};
  var rows = [
    ["Online", navigator.onLine], ["Connection type", c.effectiveType || "unknown"],
    ["Downlink (Mbit/s)", c.downlink === undefined ? "unknown" : c.downlink], ["Round trip (ms)", c.rtt === undefined ? "unknown" : c.rtt],
    ["Languages", (navigator.languages || []).join(", ")],
  ];
  ariesPage.show(ariesPage.table(rows) +
    '<h2>Probe an address</h2><p><input id="u" size="40" placeholder="https://example.com/" /> <button id="go">Time it</button></p><pre id="res"></pre>');
  document.getElementById("go").onclick = function () {
    var u = document.getElementById("u").value, res = document.getElementById("res"), t = Date.now();
    res.textContent = "Requesting…";
    fetch(u, { mode: "no-cors", cache: "no-store" }).then(function () { res.textContent = "Reached in " + (Date.now() - t) + " ms"; },
      function (e) { res.textContent = "Failed after " + (Date.now() - t) + " ms: " + e; });
  };
})();
