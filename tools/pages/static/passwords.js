/* aries://passwords/ : the saved logins (page commands in browser/aries/src/page_commands/passwords.rs). */
(function () {
  "use strict";
  var page = window.ariesPage;
  var esc = page.esc;
  var out = document.getElementById("out");
  var msg = document.getElementById("msg");
  var query = document.getElementById("query");
  var flags = { weak: {}, reused: {}, leaked: {} };
  var logins = [];
  var timer = null;

  function say(text, bad) {
    msg.textContent = text || "";
    msg.className = "msg" + (bad ? " error" : "");
  }
  function fail(error) { say(String(error && error.message ? error.message : error), true); }

  function render() {
    if (!logins.length) {
      out.innerHTML = '<p class="sub">' + (query.value ? "No passwords match." : "No saved passwords yet.") + "</p>";
      return;
    }
    out.innerHTML = logins.map(function (login) {
      var tags = "";
      if (flags.weak[login.id]) tags += '<span class="tag">weak</span>';
      if (flags.reused[login.id]) tags += '<span class="tag">reused</span>';
      if (flags.leaked[login.id]) tags += '<span class="tag">leaked ' + esc(flags.leaked[login.id]) + "x</span>";
      return '<div class="row" data-id="' + esc(login.id) + '">' +
        '<div class="site">' + esc(login.host || login.origin) + tags + "</div>" +
        '<div class="user">' + esc(login.username || "(no user name)") + "</div>" +
        '<div class="actions"><button data-act="show">Show</button><button data-act="copy">Copy</button>' +
        '<button data-act="edit">Edit</button><button data-act="delete">Delete</button></div>' +
        (login.note ? '<div class="note">' + esc(login.note) + "</div>" : "") + "</div>";
    }).join("");
  }

  function load() {
    return page.invoke("passwords_list", { query: query.value }).then(function (list) {
      logins = Array.isArray(list) ? list : [];
      render();
    }, function (error) { out.innerHTML = '<p class="error">' + esc(error) + "</p>"; });
  }

  function status() {
    return page.invoke("passwords_status").then(function (s) {
      document.getElementById("status").textContent =
        s.logins + " saved password" + (s.logins === 1 ? "" : "s") + ", kept encrypted on this computer" +
        (s.keySource === "file" ? " (the key is in a file because no keyring was found)." : ".");
      document.getElementById("offerSave").checked = !!s.settings.offerSave;
      document.getElementById("offerFill").checked = !!s.settings.offerFill;
      var never = s.settings.neverSave || [];
      document.getElementById("never").innerHTML = never.length
        ? never.map(function (origin) {
          return '<div class="row"><div class="site">' + esc(origin) + '</div><div></div><div class="actions"><button data-never="' +
            esc(origin) + '">Allow saving again</button></div></div>';
        }).join("")
        : "None.";
    }, fail);
  }

  function find(id) { return logins.filter(function (login) { return login.id === id; })[0]; }

  function reveal(id, then) {
    page.invoke("passwords_reveal", { id: id }).then(then, fail);
  }

  out.addEventListener("click", function (event) {
    var button = event.target.closest("button[data-act]");
    var row = event.target.closest(".row");
    if (!button || !row) return;
    var id = row.getAttribute("data-id");
    var act = button.getAttribute("data-act");
    if (act === "show") {
      var open = row.querySelector(".shown");
      if (open) { open.remove(); button.textContent = "Show"; return; }
      reveal(id, function (password) {
        var line = document.createElement("div");
        line.className = "shown";
        line.textContent = password;
        row.appendChild(line);
        button.textContent = "Hide";
      });
    } else if (act === "copy") {
      reveal(id, function (password) {
        (navigator.clipboard ? navigator.clipboard.writeText(password) : Promise.reject(new Error("no clipboard")))
          .then(function () { say("Password copied."); }, function () { say("Could not copy; use Show instead.", true); });
      });
    } else if (act === "edit") {
      var login = find(id);
      var user = window.prompt("User name", login ? login.username : "");
      if (user === null) return;
      var password = window.prompt("New password (leave empty to keep the current one)", "");
      if (password === null) return;
      var args = { id: id, username: user };
      if (password) args.password = password;
      page.invoke("passwords_update", args).then(function () { say("Saved."); load(); }, fail);
    } else if (act === "delete") {
      if (!window.confirm("Delete this saved password?")) return;
      page.invoke("passwords_delete", { id: id }).then(function () { say("Deleted."); load(); status(); }, fail);
    }
  });

  document.getElementById("never").addEventListener("click", function (event) {
    var origin = event.target.getAttribute && event.target.getAttribute("data-never");
    if (!origin) return;
    page.invoke("passwords_never_set", { origin: origin, never: false }).then(status, fail);
  });

  query.addEventListener("input", function () {
    clearTimeout(timer);
    timer = setTimeout(load, 150);
  });

  var form = document.getElementById("add");
  document.getElementById("new").addEventListener("click", function () { form.classList.toggle("open"); });
  document.getElementById("generate").addEventListener("click", function () {
    page.invoke("passwords_generate", { length: 20 }).then(function (value) {
      form.elements.password.type = "text";
      form.elements.password.value = value;
    }, fail);
  });
  form.addEventListener("submit", function (event) {
    event.preventDefault();
    page.invoke("passwords_save", {
      url: form.elements.url.value, username: form.elements.username.value, password: form.elements.password.value,
    }).then(function (result) {
      say(result.result === "added" ? "Saved." : result.result === "updated" ? "Updated." : "Already saved.");
      form.reset();
      form.elements.password.type = "password";
      form.classList.remove("open");
      load(); status();
    }, fail);
  });

  document.getElementById("audit").addEventListener("click", function () {
    page.invoke("passwords_audit").then(function (report) {
      flags.weak = {}; flags.reused = {};
      (report.weak || []).forEach(function (id) { flags.weak[id] = true; });
      (report.reused || []).forEach(function (group) { group.forEach(function (id) { flags.reused[id] = true; }); });
      var n = Object.keys(flags.weak).length + Object.keys(flags.reused).length;
      say(n ? "Found " + Object.keys(flags.weak).length + " weak and " + Object.keys(flags.reused).length + " reused passwords." : "No weak or reused passwords found.");
      render();
    }, fail);
  });
  document.getElementById("breach").addEventListener("click", function () {
    say("Checking (only a short hash prefix of each password leaves this computer)…");
    page.invoke("passwords_breach_check").then(function (found) {
      flags.leaked = {};
      (found || []).forEach(function (item) { flags.leaked[item.id] = item.count; });
      say(found && found.length ? found.length + " password" + (found.length === 1 ? " was" : "s were") + " found in known leaks. Change them." : "None of your passwords is in the known leaks.");
      render();
    }, fail);
  });

  ["offerSave", "offerFill"].forEach(function (name) {
    document.getElementById(name).addEventListener("change", function (event) {
      var args = {};
      args[name] = event.target.checked;
      page.invoke("passwords_settings", args).then(function () { say("Saved."); }, fail);
    });
  });

  var file = document.getElementById("file");
  document.getElementById("import").addEventListener("click", function () { file.click(); });
  file.addEventListener("change", function () {
    var chosen = file.files && file.files[0];
    if (!chosen) return;
    if (chosen.size > 8 * 1024 * 1024) { say("That file is too large.", true); return; }
    chosen.text().then(function (text) {
      return page.invoke("passwords_import_csv", { text: text });
    }).then(function (result) {
      say("Imported " + result.added + " password" + (result.added === 1 ? "" : "s") + ".");
      file.value = "";
      load(); status();
    }, fail);
  });
  document.getElementById("export").addEventListener("click", function () {
    if (!window.confirm("The file will contain every password in clear text. Continue?")) return;
    // No path: the browser shows its save dialog.
    page.invoke("passwords_export_csv", {}).then(function (done) {
      say(done ? "Exported." : "Export canceled.");
    }, fail);
  });

  load();
  status();
})();
