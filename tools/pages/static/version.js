ariesPage.invoke("aries_about").then(function (a) {
  var rows = [
    ["Aries", a.version], ["System", a.os + " " + a.arch], ["User agent", navigator.userAgent],
    ["Profile", a.profile + (a.private ? " (private window)" : "")], ["Profile folder", a.profile_dir || "default location"],
    ["Settings folder", a.config_dir], ["Cache folder", a.cache_dir], ["Log folder", a.log_dir],
    ["Sandbox", a.sandbox], ["Program", a.exe], ["Arguments", (a.args || []).join(" ") || "none"],
  ];
  ariesPage.show(ariesPage.table(rows));
}, ariesPage.fail);
