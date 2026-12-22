ariesPage.invoke("aries_flags").then(function (f) {
  var e = ariesPage.esc;
  var env = f.env.map(function (x) {
    return [x.name, (x.value === null ? "not set" : "= " + x.value) + " — " + x.about];
  });
  var args = f.arguments.map(function (x) { return [x.name, x.about]; });
  ariesPage.show("<h2>Environment</h2>" + ariesPage.table(env) + "<h2>Command line</h2>" + ariesPage.table(args) +
    "<h2>This run</h2><pre>" + e(f.args.join(" ") || "no arguments") + "</pre>");
}, ariesPage.fail);
