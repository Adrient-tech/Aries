/*
 * Aries page bridge. Loaded as a classic script by every Aries internal page
 * (settings, notes, tasks, assist, onboarding) before the Svelte app starts.
 *
 * the upstream UI's UI talks to its host through Tauri's invoke() and listen(). The
 * build (tools/pages/build_pages.sh) replaces @tauri-apps/api with small
 * shims that call the two functions defined here:
 *
 *   window.aries.invoke(command, args) -> Promise   one request to Aries
 *   window.aries.on(event, callback)   -> off()     one subscription
 *
 * Transport: pages are served by internal_pages.rs from a loopback URL
 *   http://127.0.0.1:<port>/<key>/<page>.html
 * Requests go to the same origin and key prefix:
 *   POST <prefix>__aries/invoke   {cmd, args}      -> {ok, value | error}
 *   GET  <prefix>__aries/events?after=<n>           -> {next, events:[{name, payload}]}
 * Events are delivered as window CustomEvents named like the upstream UI's own
 * ("aries:items", ...), which is what its event helpers listen for.
 * The full command list and what Aries does for each is in docs/page-commands.md.
 *
 * Modified from the upstream UI (MPL-2.0). See NOTICE-MPL.md.
 */
(function () {
  "use strict";

  // "/<key>/settings.html" -> "/<key>/". The key is the per-launch secret that
  // internal_pages.rs checks on every request.
  var prefix = location.pathname.replace(/[^/]*$/, "");
  var HEADERS = { "content-type": "application/json", "x-aries-page": "1" };

  // Commands that only make sense in the upstream UI's own window chrome. An Aries
  // page has no sidebar, dividers, haptics or work pane, so these succeed
  // without doing anything. Everything else goes to Aries.
  var NO_OP = {
    haptic: true,
    chrome_modal: true,
    chrome_menu_popup: true,
    sidebar_set_hidden: true,
    sidebar_set_width: true,
    divider_grab: true,
    divider_drag: true,
    divider_release: true,
    tab_drag_over: true,
    resource_close_ready: true,
    work_pane_hide: true,
    work_pane_show: true,
    work_pane_set_rect: true,
  };

  // Answered here: they describe this page, not browser state.
  var LOCAL = {
    ui_ready: function () {
      return true;
    },
    ui_info: function () {
      return { material: "none" };
    },
    // Stores that read the active profile need one. Aries has a single
    // profile, so publish a one-profile, no-tab projection.
    tabs_bootstrap: function () {
      setTimeout(function () {
        dispatch("aries:items", {
          projection_revision: "1",
          profile: { id: "default", name: "Aries", kind: "default" },
          spaces: [],
          active_space_id: null,
          nodes: [],
          tabs: [],
          active: null,
          split_group: null,
        });
      }, 0);
    },
  };

  function dispatch(name, payload) {
    window.dispatchEvent(new CustomEvent(name, { detail: payload }));
  }

  function invoke(command, args) {
    if (Object.prototype.hasOwnProperty.call(LOCAL, command)) {
      try {
        return Promise.resolve(LOCAL[command](args));
      } catch (error) {
        return Promise.reject(String(error));
      }
    }
    if (NO_OP[command] === true) return Promise.resolve(null);
    return fetch(prefix + "__aries/invoke", {
      method: "POST",
      headers: HEADERS,
      body: JSON.stringify({ cmd: command, args: args === undefined ? {} : args }),
    }).then(
      function (response) {
        return response.json().then(function (reply) {
          if (reply && reply.ok) return reply.value;
          return Promise.reject(reply && reply.error !== undefined ? reply.error : "aries: bad reply");
        });
      },
      function () {
        return Promise.reject("aries: host unreachable");
      },
    );
  }

  function on(name, callback) {
    var handler = function (event) {
      callback(event.detail);
    };
    window.addEventListener(name, handler);
    return function () {
      window.removeEventListener(name, handler);
    };
  }

  // One long-poll loop turns host events into window events. The host holds
  // each request open for a few seconds when nothing happened.
  var after = 0;
  var failures = 0;
  function poll() {
    fetch(prefix + "__aries/events?after=" + after, { headers: { "x-aries-page": "1" } })
      .then(function (response) {
        return response.json();
      })
      .then(function (batch) {
        failures = 0;
        if (typeof batch.next === "number") after = batch.next;
        (batch.events || []).forEach(function (item) {
          dispatch(item.name, item.payload);
        });
        poll();
      })
      .catch(function () {
        // Back off up to 5 s; the host may be restarting.
        failures = Math.min(failures + 1, 10);
        setTimeout(poll, Math.min(500 * failures, 5000));
      });
  }

  window.aries = { invoke: invoke, on: on };
  poll();
})();
