/* Helpers for the plain aries:// information pages (window.aries is defined by aries-bridge.js). */
(function () {
  "use strict";
  function esc(text) {
    return String(text).replace(/[&<>"]/g, function (c) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c];
    });
  }
  window.ariesPage = {
    esc: esc,
    invoke: function (cmd, args) { return window.aries.invoke(cmd, args || {}); },
    table: function (rows) {
      return "<table>" + rows.map(function (r) {
        return "<tr><td>" + esc(r[0]) + "</td><td>" + (r[2] ? r[1] : esc(r[1] === null || r[1] === undefined ? "" : r[1])) + "</td></tr>";
      }).join("") + "</table>";
    },
    show: function (html) { document.getElementById("out").innerHTML = html; },
    fail: function (error) { document.getElementById("out").innerHTML = '<p class="error">' + esc(error) + "</p>"; },
  };
})();
