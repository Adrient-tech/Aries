// Aries form agent: finds login, sign-up, address and card forms, reports
// what the user does with them, and fills them when the browser asks.
//
// It runs in the page, so it never holds a saved secret: the browser window
// draws the suggestion dropdown and the save prompt itself, and sends the
// values to `fill` only after the user picked something. The browser reads
// events with `poll()` and talks back with `fill`, `fillNew` and `fillForm`.
// The global is named with a per-page random nonce that only the browser
// knows (`__NONCE__` is replaced before injection).
(() => {
  "use strict";
  const NAME = "__ariesPw_" + "__NONCE__";
  if (window[NAME] || !/^https?:$/.test(location.protocol)) return;

  const valueSetters = new Map([
    [HTMLInputElement, Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set],
    [HTMLTextAreaElement, Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set],
    [HTMLSelectElement, Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set],
  ]);
  const PENDING_KEY = "__aries_pw_pending";
  const MAX_FORMS = 200;
  const queue = [];
  const roots = [];

  // ---- small helpers --------------------------------------------------

  const visible = (el) => {
    if (!el.isConnected || el.type === "hidden" || el.disabled) return false;
    if (!el.getClientRects().length) return false;
    const style = getComputedStyle(el);
    return style.visibility !== "hidden" && style.display !== "none";
  };

  const setValue = (el, value) => {
    const setter = valueSetters.get(el.constructor) || valueSetters.get(Object.getPrototypeOf(el).constructor);
    if (setter) setter.call(el, value);
    else el.value = value;
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };

  const rootOf = (el) => el.form || el.closest("form") || document.documentElement;

  const rootId = (root) => {
    let id = roots.indexOf(root);
    if (id < 0 && roots.length < MAX_FORMS) {
      roots.push(root);
      id = roots.length - 1;
    }
    return id;
  };

  const inputsOf = (root) =>
    Array.from(root.querySelectorAll("input,select,textarea")).filter(
      (el) => visible(el) && !el.readOnly,
    );

  const labelText = (el) => {
    const parts = [el.name, el.id, el.placeholder, el.getAttribute("aria-label")];
    if (el.labels && el.labels.length) parts.push(el.labels[0].textContent);
    return parts.filter(Boolean).join(" ").toLowerCase();
  };

  // ---- field classification --------------------------------------------

  const AUTOCOMPLETE = new Set([
    "name", "given-name", "family-name", "email", "tel", "organization",
    "street-address", "address-line1", "address-line2", "address-level1",
    "address-level2", "postal-code", "country", "country-name",
    "cc-number", "cc-name", "cc-exp", "cc-exp-month", "cc-exp-year", "cc-csc",
  ]);
  const HEURISTICS = [
    ["cc-number", /card.?(number|no)|cc.?num|ccnumber|cardnumber/],
    ["cc-csc", /cvv|cvc|csc|security.?code/],
    ["cc-exp-month", /exp.*month|expiry.?m|exp-?mm/],
    ["cc-exp-year", /exp.*year|expiry.?y|exp-?yy/],
    ["cc-exp", /expir|exp.?date|valid.?thru/],
    ["cc-name", /name.?on.?card|card.?holder|cardname/],
    ["postal-code", /zip|postal|post.?code|pincode|pin.?code/],
    ["address-line2", /address.?(line)?.?2|apartment|suite|unit/],
    ["address-line1", /address.?(line)?.?1|street|address/],
    ["address-level2", /city|town/],
    ["address-level1", /state|province|region/],
    ["country", /country/],
    ["organization", /company|organi[sz]ation/],
    ["tel", /phone|mobile|tel\b/],
    ["email", /e-?mail/],
    ["given-name", /first.?name|given.?name|fname/],
    ["family-name", /last.?name|family.?name|surname|lname/],
    ["name", /full.?name|^name\b|\bname$/],
  ];

  const autocompleteToken = (el) => {
    const tokens = (el.getAttribute("autocomplete") || "").toLowerCase().split(/\s+/).filter(Boolean);
    return tokens;
  };

  const passwordFields = (root) =>
    inputsOf(root).filter((el) => el.type === "password");

  // The kind of one field: "password", "newPassword", "username",
  // "address:<token>", "card:<token>" or null.
  const classify = (el) => {
    if (!(el instanceof HTMLElement) || !visible(el)) return null;
    const tokens = autocompleteToken(el);
    if (el.type === "password") {
      if (tokens.includes("new-password")) return "newPassword";
      if (tokens.includes("current-password")) return "password";
      const all = passwordFields(rootOf(el));
      const index = all.indexOf(el);
      if (all.length === 1) return "password";
      if (all.length >= 3) return index === 0 ? "password" : "newPassword";
      return "newPassword";
    }
    if (el.tagName === "INPUT" && !["text", "email", "tel", "search", "url", "number", ""].includes(el.type)) return null;
    for (const token of tokens) {
      if (token === "username") return "username";
      if (AUTOCOMPLETE.has(token)) return token.startsWith("cc-") ? "card:" + token : "address:" + token;
    }
    const root = rootOf(el);
    const pw = passwordFields(root);
    if (pw.length && el.tagName === "INPUT") {
      // A text field before a password field is the user name.
      if (pw.some((p) => el.compareDocumentPosition(p) & Node.DOCUMENT_POSITION_FOLLOWING)) return "username";
    }
    const text = labelText(el);
    if (/user.?(name|id)|login|account/.test(text) && !/e-?mail/.test(text) && pw.length) return "username";
    for (const [token, pattern] of HEURISTICS) {
      if (pattern.test(text)) return token.startsWith("cc-") ? "card:" + token : "address:" + token;
    }
    return null;
  };

  const usernameFor = (pw) => {
    const root = rootOf(pw);
    const candidates = inputsOf(root).filter(
      (el) => el.tagName === "INPUT" && ["text", "email", "tel", ""].includes(el.type),
    );
    const explicit = candidates.find((el) => autocompleteToken(el).includes("username"));
    if (explicit) return explicit;
    const before = candidates.filter((el) => el.compareDocumentPosition(pw) & Node.DOCUMENT_POSITION_FOLLOWING);
    return before.length ? before[before.length - 1] : candidates[0] || null;
  };

  // ---- focus events -----------------------------------------------------

  let lastFocus = null;
  let blurTimer = 0;
  document.addEventListener("focusin", (event) => {
    clearTimeout(blurTimer);
    const el = event.target;
    const kind = classify(el);
    if (!kind) return;
    const now = Date.now();
    if (lastFocus && lastFocus.el === el && now - lastFocus.time < 1500) return;
    lastFocus = { el, time: now };
    const rect = el.getBoundingClientRect();
    queue.push({
      type: "focus",
      field: kind,
      formId: rootId(rootOf(el)),
      rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
    });
  }, true);
  document.addEventListener("focusout", () => {
    clearTimeout(blurTimer);
    blurTimer = setTimeout(() => {
      lastFocus = null;
      queue.push({ type: "blur" });
    }, 150);
  }, true);

  // ---- submit capture ---------------------------------------------------

  let pending = null;

  // Reads the credentials the user typed into `root`, or null.
  const readCredentials = (root) => {
    const filled = passwordFields(root).filter((el) => el.value);
    if (!filled.length) return null;
    const current = filled.find((el) => classify(el) === "password");
    const fresh = filled.filter((el) => classify(el) === "newPassword");
    const chosen = fresh.length ? fresh[0] : current;
    if (!chosen || chosen.value.length > 1024) return null;
    if (fresh.length > 1 && fresh[0].value !== fresh[1].value) return null; // confirm box does not match
    const user = usernameFor(chosen);
    return {
      kind: fresh.length ? (current ? "change" : "signup") : "login",
      username: user ? user.value.slice(0, 512) : "",
      password: chosen.value,
      oldPassword: fresh.length && current ? current.value : "",
    };
  };

  const stillHasPasswordField = () => passwordFields(document.documentElement).length > 0;

  const send = (credentials, afterNavigation) => {
    queue.push({
      type: "submit",
      kind: credentials.kind,
      username: credentials.username,
      password: credentials.password,
      oldPassword: credentials.oldPassword,
      afterNavigation,
    });
  };

  // For pages that stay put (single-page apps): send once the password field
  // is gone, which means the login worked. If it is still there after a few
  // seconds the login most likely failed, so nothing is offered.
  const waitThenSend = (credentials, deadline) => {
    if (pending !== credentials) return;
    if (!stillHasPasswordField()) {
      pending = null;
      try { sessionStorage.removeItem(PENDING_KEY); } catch (_) {}
      send(credentials, false);
    } else if (Date.now() < deadline) {
      setTimeout(() => waitThenSend(credentials, deadline), 700);
    } else {
      pending = null;
      try { sessionStorage.removeItem(PENDING_KEY); } catch (_) {}
    }
  };

  let lastCapture = "";
  const capture = (root) => {
    const credentials = readCredentials(root);
    if (!credentials) return;
    const signature = credentials.username + "\n" + credentials.password;
    const now = Date.now();
    if (signature === lastCapture && pending) return;
    lastCapture = signature;
    pending = credentials;
    // Kept for the next page of this tab (same origin only) in case the
    // submit navigates; removed as soon as it is sent or dropped.
    try {
      sessionStorage.setItem(PENDING_KEY, JSON.stringify({ ...credentials, time: now }));
    } catch (_) {}
    setTimeout(() => waitThenSend(credentials, now + 6000), 1200);
  };

  document.addEventListener("submit", (event) => {
    const form = event.target;
    if (form instanceof HTMLFormElement) capture(form);
  }, true);
  document.addEventListener("click", (event) => {
    const button = event.target instanceof Element ? event.target.closest("button,input[type=submit],input[type=image],[role=button]") : null;
    if (!button || button.type === "reset") return;
    capture(button.form || button.closest("form") || document.documentElement);
  }, true);
  document.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && event.target instanceof HTMLInputElement) capture(rootOf(event.target));
  }, true);

  // After a navigation: the credentials saved by the previous page are sent
  // when this page no longer shows a password field.
  const restore = () => {
    let stored = null;
    try {
      stored = JSON.parse(sessionStorage.getItem(PENDING_KEY) || "null");
      sessionStorage.removeItem(PENDING_KEY);
    } catch (_) {}
    if (!stored || Date.now() - stored.time > 60000 || !stored.password) return;
    setTimeout(() => {
      if (!stillHasPasswordField()) send(stored, true);
    }, 800);
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", restore, { once: true });
  else restore();

  // ---- filling (called by the browser after the user chose) -------------

  const fieldsOfKind = (root, kinds) =>
    inputsOf(root).filter((el) => kinds.includes(classify(el)));

  const firstLoginRoot = () => {
    const pw = passwordFields(document.documentElement)[0];
    if (pw) return rootOf(pw);
    const user = inputsOf(document.documentElement).find((el) => classify(el) === "username");
    return user ? rootOf(user) : null;
  };

  const fill = ({ formId, username, password }) => {
    const root = roots[formId] && roots[formId].isConnected ? roots[formId] : firstLoginRoot();
    if (!root) return 0;
    let count = 0;
    const users = fieldsOfKind(root, ["username"]);
    if (username != null && users.length) {
      setValue(users[0], username);
      count++;
    }
    const pw = fieldsOfKind(root, ["password"]);
    if (password != null && pw.length) {
      setValue(pw[0], password);
      count++;
    }
    return count;
  };

  const fillNew = ({ formId, password }) => {
    const root = roots[formId] && roots[formId].isConnected ? roots[formId] : firstLoginRoot();
    if (!root) return 0;
    const fields = fieldsOfKind(root, ["newPassword"]);
    fields.forEach((el) => setValue(el, password));
    return fields.length;
  };

  const setSelect = (el, value) => {
    const wanted = String(value).toLowerCase();
    const option = Array.from(el.options).find(
      (o) => o.value.toLowerCase() === wanted || o.textContent.trim().toLowerCase() === wanted,
    );
    if (option) setValue(el, option.value);
    return !!option;
  };

  // values: { token: text } with the autocomplete tokens, e.g. "given-name".
  const fillForm = ({ formId, kind, values }) => {
    const root = roots[formId] && roots[formId].isConnected ? roots[formId] : document.documentElement;
    let count = 0;
    for (const el of inputsOf(root)) {
      const field = classify(el);
      if (!field || !field.startsWith(kind + ":")) continue;
      let token = field.slice(kind.length + 1);
      let value = values[token];
      if (token === "country-name") value = values.country;
      if (token === "cc-exp" && values["cc-exp-month"] && values["cc-exp-year"]) {
        value = values["cc-exp-month"].padStart(2, "0") + "/" + values["cc-exp-year"].slice(-2);
      }
      if (value == null || value === "") continue;
      if (el.tagName === "SELECT") {
        if (setSelect(el, value)) count++;
      } else {
        setValue(el, String(value));
        count++;
      }
    }
    return count;
  };

  const hub = {
    // Events since the last call: focus, blur, submit and credential requests.
    poll: () => queue.splice(0, 20),
    fill,
    fillNew,
    fillForm,
    queue,
  };
  Object.defineProperty(window, NAME, { value: hub, enumerable: false, configurable: false, writable: false });
})();
