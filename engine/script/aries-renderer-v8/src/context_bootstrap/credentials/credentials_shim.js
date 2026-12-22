// Aries WebAuthn bridge: `navigator.credentials.create/get({publicKey})`.
//
// Runs after `form_agent.js` in the same injection and shares its hub. A
// request is queued for the browser (it appears in `poll()`), the browser asks
// the user and signs with the vault or a USB security key, then calls
// `resolveRequest`. The page never sees a private key. Calls without a
// `publicKey` option go to the engine's own implementation unchanged.
//
// Not supported, and answered honestly: conditional mediation (the promise
// stays pending until the page aborts it) and user verification (the
// platform authenticator reports "not available").
(() => {
  "use strict";
  const hub = window["__ariesPw_" + "__NONCE__"];
  if (!hub || !window.isSecureContext || window !== window.top || !navigator.credentials) return;

  const credentials = navigator.credentials;
  const originalCreate = credentials.create.bind(credentials);
  const originalGet = credentials.get.bind(credentials);
  const pending = new Map();
  let nextId = 1;

  // ---- base64url -----------------------------------------------------------

  const toBuffer = (source) => {
    if (source instanceof ArrayBuffer) return new Uint8Array(source);
    if (ArrayBuffer.isView(source)) return new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
    throw new TypeError("expected a BufferSource");
  };
  const encode = (source) => {
    const bytes = toBuffer(source);
    let text = "";
    for (let i = 0; i < bytes.length; i++) text += String.fromCharCode(bytes[i]);
    return btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  };
  const decode = (text) => {
    const padded = text.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((text.length + 3) % 4);
    const raw = atob(padded);
    const bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    return bytes.buffer;
  };

  const fail = (name, message) => new DOMException(message, name);

  // Host errors arrive as "<DOMException name>: message".
  const hostError = (text) => {
    const match = /^(\w+Error): (.*)$/s.exec(String(text));
    return match ? fail(match[1], match[2]) : fail("NotAllowedError", String(text));
  };

  // ---- credential objects ----------------------------------------------------

  const withPrototype = (object, constructorName) => {
    const ctor = window[constructorName];
    if (ctor && ctor.prototype) Object.setPrototypeOf(object, ctor.prototype);
    return object;
  };

  const common = (result, response, attachment) => {
    const rawId = decode(result.id);
    const credential = {
      id: result.id,
      rawId,
      type: "public-key",
      authenticatorAttachment: attachment,
      response,
      getClientExtensionResults: () => ({}),
    };
    credential.toJSON = () => ({
      id: result.id,
      rawId: result.id,
      type: "public-key",
      authenticatorAttachment: attachment,
      clientExtensionResults: {},
      response: response.toJSON(),
    });
    return withPrototype(credential, "PublicKeyCredential");
  };

  const makeAttestation = (result) => {
    const response = {
      clientDataJSON: decode(result.clientDataJSON),
      attestationObject: decode(result.attestationObject),
      getTransports: () => result.transports.slice(),
      getAuthenticatorData: () => decode(result.authData),
      getPublicKey: () => (result.publicKey ? decode(result.publicKey) : null),
      getPublicKeyAlgorithm: () => result.publicKeyAlgorithm,
    };
    response.toJSON = () => ({
      clientDataJSON: result.clientDataJSON,
      attestationObject: result.attestationObject,
      authenticatorData: result.authData,
      transports: result.transports.slice(),
      publicKey: result.publicKey,
      publicKeyAlgorithm: result.publicKeyAlgorithm,
    });
    withPrototype(response, "AuthenticatorAttestationResponse");
    return common(result, response, result.transports.includes("usb") ? "cross-platform" : "platform");
  };

  const makeAssertion = (result) => {
    const response = {
      clientDataJSON: decode(result.clientDataJSON),
      authenticatorData: decode(result.authenticatorData),
      signature: decode(result.signature),
      userHandle: result.userHandle ? decode(result.userHandle) : null,
    };
    response.toJSON = () => ({
      clientDataJSON: result.clientDataJSON,
      authenticatorData: result.authenticatorData,
      signature: result.signature,
      userHandle: result.userHandle,
    });
    withPrototype(response, "AuthenticatorAssertionResponse");
    return common(result, response, result.usb ? "cross-platform" : "platform");
  };

  // ---- requests -----------------------------------------------------------------

  const request = (op, payload, signal, timeout) =>
    new Promise((resolve, reject) => {
      if (signal && signal.aborted) {
        reject(signal.reason);
        return;
      }
      const id = nextId++;
      const entry = { op, resolve, reject, timer: 0, signal, onAbort: null };
      const finish = () => {
        clearTimeout(entry.timer);
        if (signal && entry.onAbort) signal.removeEventListener("abort", entry.onAbort);
        pending.delete(id);
      };
      entry.finish = finish;
      entry.timer = setTimeout(() => {
        finish();
        hub.queue.push({ type: "credential-cancel", id });
        reject(fail("NotAllowedError", "The operation timed out or was not allowed."));
      }, Math.min(Math.max(timeout || 120000, 10000), 600000));
      if (signal) {
        entry.onAbort = () => {
          finish();
          hub.queue.push({ type: "credential-cancel", id });
          reject(signal.reason);
        };
        signal.addEventListener("abort", entry.onAbort, { once: true });
      }
      pending.set(id, entry);
      hub.queue.push({ type: "credential-request", id, op, ...payload });
    });

  // Called by the browser with the outcome of request `id`.
  hub.resolveRequest = (id, ok, result) => {
    const entry = pending.get(id);
    if (!entry) return false;
    entry.finish();
    if (!ok) {
      entry.reject(hostError(result));
      return true;
    }
    try {
      entry.resolve(entry.op === "create" ? makeAttestation(result) : makeAssertion(result));
    } catch (error) {
      entry.reject(fail("UnknownError", "Could not build the credential."));
    }
    return true;
  };

  const ids = (list) =>
    Array.isArray(list)
      ? list.filter((item) => item && item.type === "public-key").map((item) => encode(item.id))
      : [];

  const create = (options) => {
    const pk = options.publicKey;
    try {
      if (!pk.rp || !pk.user || !pk.challenge) throw new TypeError("publicKey needs rp, user and challenge");
      const params = pk.pubKeyCredParams;
      if (Array.isArray(params) && params.length && !params.some((p) => p.type === "public-key" && p.alg === -7)) {
        return Promise.reject(fail("NotSupportedError", "Aries supports ES256 passkeys only."));
      }
      const selection = pk.authenticatorSelection || {};
      return request("create", {
        rpId: pk.rp.id || undefined,
        rpName: String(pk.rp.name || ""),
        challenge: encode(pk.challenge),
        userId: encode(pk.user.id),
        userName: String(pk.user.name || ""),
        displayName: String(pk.user.displayName || ""),
        excludeIds: ids(pk.excludeCredentials),
        attachment: selection.authenticatorAttachment || "",
        residentKey: selection.residentKey === "required" || selection.requireResidentKey === true,
        userVerification: selection.userVerification || "preferred",
      }, options.signal, pk.timeout);
    } catch (error) {
      return Promise.reject(error instanceof DOMException ? error : new TypeError(String(error && error.message || error)));
    }
  };

  const get = (options) => {
    const pk = options.publicKey;
    if (options.mediation === "conditional") {
      // Not supported: stay pending until the page aborts, like a browser
      // whose user never picks a passkey from the autofill list.
      return new Promise((_, reject) => {
        if (options.signal) options.signal.addEventListener("abort", () => reject(options.signal.reason), { once: true });
      });
    }
    try {
      if (!pk.challenge) throw new TypeError("publicKey needs a challenge");
      return request("get", {
        rpId: pk.rpId || undefined,
        challenge: encode(pk.challenge),
        allowIds: ids(pk.allowCredentials),
        userVerification: pk.userVerification || "preferred",
      }, options.signal, pk.timeout);
    } catch (error) {
      return Promise.reject(new TypeError(String(error && error.message || error)));
    }
  };

  const define = (name, fn) =>
    Object.defineProperty(credentials, name, { value: fn, writable: true, configurable: true, enumerable: false });
  define("create", function create_(options) {
    return options && options.publicKey ? create(options) : originalCreate(options);
  });
  define("get", function get_(options) {
    return options && options.publicKey ? get(options) : originalGet(options);
  });

  // Capability answers must match what really works.
  if (window.PublicKeyCredential) {
    const statics = {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(false),
      isConditionalMediationAvailable: () => Promise.resolve(false),
    };
    for (const [name, fn] of Object.entries(statics)) {
      Object.defineProperty(window.PublicKeyCredential, name, { value: fn, writable: true, configurable: true, enumerable: false });
    }
  }
})();
