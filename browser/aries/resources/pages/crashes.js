ariesPage.invoke("aries_crashes").then(function (c) {
  var e = ariesPage.esc;
  var html = '<p class="sub">Folder: ' + e(c.dir) + "</p>";
  if (!c.files.length) html += "<p>No logs yet.</p>";
  c.files.forEach(function (f) {
    html += "<h2>" + e(f.name) + (f.crash ? " — crash report" : "") + " (" + f.bytes + " bytes)</h2><pre>" + e(f.tail) + "</pre>";
  });
  ariesPage.show(html);
}, ariesPage.fail);
