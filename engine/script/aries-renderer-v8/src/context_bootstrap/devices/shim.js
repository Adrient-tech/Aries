// Page side of the Aries device APIs (WebUSB, WebHID, Web Serial, Web Bluetooth,
// Web MIDI, Gamepad, WebXR). Evaluated once per secure Window realm. Evaluates
// to a function that takes the private native entry point:
//
//   native(op: string, argsJson: string) -> string   (JSON, see aries-devices)
//
// The entry point is captured here and never stored on a page-visible object.
// Anything that can block (choosers, transfers) comes back as {pending: id}
// and is polled with the "poll" op until it finishes.
(function (native) {
  'use strict';
  const g = globalThis;
  const { Promise, JSON, Object, Map, Uint8Array, DataView, Float32Array, Symbol, Math, Array } = g;
  const setTimer = g.setTimeout.bind(g);
  const clearTimer = g.clearTimeout.bind(g);
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const define = Object.defineProperty;
  const report = (e) => { try { if (g.reportError) g.reportError(e); } catch (_) { /* ignore */ } };
  // Own data properties shadow accessors on native prototypes (Object.assign would hit them).
  const setOwn = (obj, props) => { for (const k of Object.keys(props)) define(obj, k, { value: props[k], writable: true, enumerable: true, configurable: true }); return obj; };
  const hidden = (obj, name, value) => define(obj, name, { value, writable: true, configurable: true, enumerable: false });

  // ---- bridge ------------------------------------------------------------
  function failure(e) {
    if (e.name === 'TypeError') return new g.TypeError(e.message);
    return new g.DOMException(e.message, e.name);
  }
  function rawCall(op, args) { return parse(native(op, stringify(args || {}))); }
  function callSync(op, args) {
    const r = rawCall(op, args);
    if (r.error) throw failure(r.error);
    return r.ok;
  }
  function call(op, args) {
    return new Promise((resolve, reject) => {
      let delay = 8;
      const step = (r) => {
        if (r.pending !== undefined) {
          const id = r.pending;
          delay = Math.min(delay * 1.5, 100);
          setTimer(() => { try { step(rawCall('poll', { id })); } catch (e) { reject(e); } }, delay);
        } else if (r.error) reject(failure(r.error));
        else resolve(r.ok);
      };
      try { step(rawCall(op, args)); } catch (e) { reject(e); }
    });
  }
  const toBytes = (src) => src instanceof ArrayBuffer ? new Uint8Array(src)
    : new Uint8Array(src.buffer, src.byteOffset, src.byteLength);
  function toB64(src) {
    const bytes = toBytes(src);
    let s = '';
    for (let i = 0; i < bytes.length; i += 8192) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
    return g.btoa(s);
  }
  function fromB64(text) {
    const s = g.atob(text || '');
    const out = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
    return out;
  }
  const dataView = (b64) => { const u = fromB64(b64); return new DataView(u.buffer, 0, u.length); };

  // ---- tiny event target (the native one only accepts native objects) ------
  function makeTarget(obj, types) {
    const listeners = new Map();
    hidden(obj, 'addEventListener', function (type, fn, opts) {
      if (typeof fn !== 'function' && !(fn && typeof fn.handleEvent === 'function')) return;
      const once = !!(opts && typeof opts === 'object' && opts.once);
      const list = listeners.get(type) || [];
      if (!list.some((l) => l.fn === fn)) list.push({ fn, once });
      listeners.set(type, list);
    });
    hidden(obj, 'removeEventListener', function (type, fn) {
      const list = listeners.get(type);
      if (list) listeners.set(type, list.filter((l) => l.fn !== fn));
    });
    hidden(obj, 'dispatchEvent', function (ev) { deliver(ev); return true; });
    const handlers = {};
    for (const type of types) {
      define(obj, 'on' + type, {
        get() { return handlers[type] || null; },
        set(v) { handlers[type] = typeof v === 'function' ? v : null; },
        enumerable: true, configurable: true,
      });
    }
    function deliver(ev) {
      const h = handlers[ev.type];
      if (h) { try { h.call(obj, ev); } catch (e) { report(e); } }
      for (const l of (listeners.get(ev.type) || []).slice()) {
        if (l.once) obj.removeEventListener(ev.type, l.fn);
        try { typeof l.fn === 'function' ? l.fn.call(obj, ev) : l.fn.handleEvent(ev); } catch (e) { report(e); }
      }
    }
    hidden(obj, '__listens', (type) => !!handlers[type] || (listeners.get(type) || []).length > 0);
    hidden(obj, '__fire', (type, init, Ctor) => {
      let ev;
      try { ev = Ctor ? new Ctor(type, init) : new g.Event(type); } catch (_) { ev = new g.Event(type); }
      for (const k of Object.keys(init || {})) if (!(k in ev) || ev[k] === undefined) define(ev, k, { value: init[k], configurable: true });
      define(ev, 'target', { value: obj, configurable: true });
      define(ev, 'currentTarget', { value: obj, configurable: true });
      deliver(ev);
    });
  }
  function expose(C, name, parentProto) {
    define(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    define(C, 'name', { value: name, configurable: true });
    define(g, name, { value: C, writable: true, configurable: true, enumerable: false });
  }
  const KEY = Symbol('aries.device');

  // =========================================================================
  // WebUSB
  // =========================================================================
  class USBEndpoint { constructor(e) { Object.assign(this, e); } }
  class USBAlternateInterface {
    constructor(a) { Object.assign(this, a, { endpoints: a.endpoints.map((e) => new USBEndpoint(e)), interfaceName: null }); }
  }
  class USBInterface {
    constructor(i) {
      this.interfaceNumber = i.interfaceNumber;
      this.alternates = i.alternates.map((a) => new USBAlternateInterface(a));
      this.alternate = this.alternates[0] || null;
      this.claimed = false;
    }
  }
  class USBConfiguration {
    constructor(c) {
      this.configurationValue = c.configurationValue;
      this.configurationName = null;
      this.interfaces = c.interfaces.map((i) => new USBInterface(i));
    }
  }
  class USBInTransferResult { constructor(status, data) { this.status = status; this.data = data || null; } }
  class USBOutTransferResult { constructor(status, n) { this.status = status; this.bytesWritten = n || 0; } }
  class USBControlTransferInResult extends USBInTransferResult {}

  class USBDevice {
    constructor(info) {
      hidden(this, KEY, info.key);
      Object.assign(this, {
        usbVersionMajor: info.usbVersionMajor, usbVersionMinor: info.usbVersionMinor, usbVersionSubminor: info.usbVersionSubminor,
        deviceClass: info.deviceClass, deviceSubclass: info.deviceSubclass, deviceProtocol: info.deviceProtocol,
        vendorId: info.vendorId, productId: info.productId,
        deviceVersionMajor: info.deviceVersionMajor, deviceVersionMinor: info.deviceVersionMinor, deviceVersionSubminor: info.deviceVersionSubminor,
        manufacturerName: info.manufacturerName || null, productName: info.productName || null, serialNumber: info.serialNumber || null,
        configurations: info.configurations.map((c) => new USBConfiguration(c)),
      });
      hidden(this, '_open', false);
      hidden(this, '_config', this.configurations.length === 1 ? this.configurations[0] : null);
    }
    get opened() { return this._open; }
    get configuration() { return this._config; }
    _need() { if (!this._open) throw new g.DOMException('The device must be opened first.', 'InvalidStateError'); }
    async open() { await call('usb.open', { key: this[KEY] }); this._open = true; }
    async close() {
      await call('usb.close', { key: this[KEY] });
      this._open = false;
      if (this._config) for (const i of this._config.interfaces) i.claimed = false;
    }
    async forget() { await call('usb.forget', { key: this[KEY] }); this._open = false; }
    async selectConfiguration(value) {
      this._need();
      await call('usb.selectConfiguration', { key: this[KEY], value });
      this._config = this.configurations.find((c) => c.configurationValue === value) || null;
    }
    async claimInterface(n) {
      this._need();
      await call('usb.claimInterface', { key: this[KEY], interfaceNumber: n });
      const i = this._config && this._config.interfaces.find((x) => x.interfaceNumber === n);
      if (i) i.claimed = true;
    }
    async releaseInterface(n) {
      this._need();
      await call('usb.releaseInterface', { key: this[KEY], interfaceNumber: n });
      const i = this._config && this._config.interfaces.find((x) => x.interfaceNumber === n);
      if (i) i.claimed = false;
    }
    async selectAlternateInterface(n, alt) {
      this._need();
      await call('usb.selectAlternateInterface', { key: this[KEY], interfaceNumber: n, alternateSetting: alt });
      const i = this._config && this._config.interfaces.find((x) => x.interfaceNumber === n);
      if (i) i.alternate = i.alternates.find((a) => a.alternateSetting === alt) || i.alternate;
    }
    async controlTransferIn(setup, length) {
      this._need();
      const r = await call('usb.controlTransferIn', { key: this[KEY], setup, length });
      return new USBControlTransferInResult(r.status, r.data === undefined ? null : dataView(r.data));
    }
    async controlTransferOut(setup, data) {
      this._need();
      const r = await call('usb.controlTransferOut', { key: this[KEY], setup, data: data ? toB64(data) : '' });
      return new USBOutTransferResult(r.status, r.bytesWritten);
    }
    async transferIn(endpointNumber, length) {
      this._need();
      const r = await call('usb.transferIn', { key: this[KEY], endpointNumber, length });
      return new USBInTransferResult(r.status, r.data === undefined ? null : dataView(r.data));
    }
    async transferOut(endpointNumber, data) {
      this._need();
      const r = await call('usb.transferOut', { key: this[KEY], endpointNumber, data: toB64(data) });
      return new USBOutTransferResult(r.status, r.bytesWritten);
    }
    async clearHalt(direction, endpointNumber) { this._need(); await call('usb.clearHalt', { key: this[KEY], direction, endpointNumber }); }
    async reset() { this._need(); await call('usb.reset', { key: this[KEY] }); }
  }
  const usbDevices = new Map();
  const usbWrap = (info) => { let d = usbDevices.get(info.key); if (!d) { d = new USBDevice(info); usbDevices.set(info.key, d); } return d; };
  class USB {
    constructor() { makeTarget(this, ['connect', 'disconnect']); }
    async getDevices() { return (await call('usb.getDevices')).map(usbWrap); }
    async requestDevice(options) {
      if (!options || !Array.isArray(options.filters)) throw new g.TypeError("Failed to execute 'requestDevice' on 'USB': required member filters is undefined.");
      return usbWrap(await call('usb.requestDevice', { filters: options.filters }));
    }
  }
  for (const [C, n] of [[USB, 'USB'], [USBDevice, 'USBDevice'], [USBConfiguration, 'USBConfiguration'], [USBInterface, 'USBInterface'],
    [USBAlternateInterface, 'USBAlternateInterface'], [USBEndpoint, 'USBEndpoint'], [USBInTransferResult, 'USBInTransferResult'],
    [USBOutTransferResult, 'USBOutTransferResult'], [USBControlTransferInResult, 'USBControlTransferInResult']]) expose(C, n);
  const usb = new USB();

  // =========================================================================
  // WebHID
  // =========================================================================
  const hidDevices = new Map();
  const hidOpen = new Set();
  let hidTimer = 0;
  function hidPump() {
    hidTimer = 0;
    for (const dev of hidOpen) {
      let r;
      try { r = callSync('hid.drain', { key: dev[KEY] }); } catch (_) { continue; }
      for (const rep of r.reports) dev.__fire('inputreport', { device: dev, reportId: rep.reportId, data: dataView(rep.data) });
      if (r.closed) hidOpen.delete(dev);
    }
    if (hidOpen.size) hidTimer = setTimer(hidPump, 8);
  }
  class HIDDevice {
    constructor(info) {
      hidden(this, KEY, info.key);
      makeTarget(this, ['inputreport']);
      Object.assign(this, { vendorId: info.vendorId, productId: info.productId, productName: info.productName, collections: info.collections });
      hidden(this, '_open', !!info.opened);
    }
    get opened() { return this._open; }
    async open() {
      await call('hid.open', { key: this[KEY] });
      this._open = true; hidOpen.add(this);
      if (!hidTimer) hidTimer = setTimer(hidPump, 8);
    }
    async close() { await call('hid.close', { key: this[KEY] }); this._open = false; hidOpen.delete(this); }
    async forget() { hidOpen.delete(this); this._open = false; await call('hid.forget', { key: this[KEY] }); }
    async sendReport(reportId, data) { await call('hid.sendReport', { key: this[KEY], reportId, data: toB64(data) }); }
    async sendFeatureReport(reportId, data) { await call('hid.sendFeatureReport', { key: this[KEY], reportId, data: toB64(data) }); }
    async receiveFeatureReport(reportId) { return dataView((await call('hid.receiveFeatureReport', { key: this[KEY], reportId })).data); }
  }
  const hidWrap = (info) => { let d = hidDevices.get(info.key); if (!d) { d = new HIDDevice(info); hidDevices.set(info.key, d); } return d; };
  class HID {
    constructor() { makeTarget(this, ['connect', 'disconnect']); }
    async getDevices() { return (await call('hid.getDevices')).map(hidWrap); }
    async requestDevice(options) {
      if (!options || !Array.isArray(options.filters)) throw new g.TypeError("Failed to execute 'requestDevice' on 'HID': required member filters is undefined.");
      return (await call('hid.requestDevice', { filters: options.filters })).map(hidWrap);
    }
  }
  expose(HID, 'HID'); expose(HIDDevice, 'HIDDevice');
  const hid = new HID();

  // =========================================================================
  // Web Serial
  // =========================================================================
  const serialPorts = new Map();
  class SerialPort {
    constructor(info) {
      hidden(this, KEY, info.key);
      hidden(this, '_info', info);
      hidden(this, '_readable', null); hidden(this, '_writable', null); hidden(this, '_stop', false);
      makeTarget(this, ['connect', 'disconnect']);
    }
    getInfo() {
      const out = {};
      if (this._info.usbVendorId !== undefined) { out.usbVendorId = this._info.usbVendorId; out.usbProductId = this._info.usbProductId; }
      return out;
    }
    get readable() { return this._readable; }
    get writable() { return this._writable; }
    async open(options) {
      if (!options || typeof options.baudRate !== 'number' || options.baudRate <= 0) throw new g.TypeError("Failed to execute 'open' on 'SerialPort': required member baudRate is undefined.");
      if (this._readable) throw new g.DOMException('The port is already open.', 'InvalidStateError');
      await call('serial.open', Object.assign({ key: this[KEY] }, options));
      this._stop = false;
      const key = this[KEY], self = this;
      this._readable = new g.ReadableStream({
        pull(controller) {
          return new Promise((resolve, reject) => {
            const tick = () => {
              if (self._stop) { try { controller.close(); } catch (_) {} resolve(); return; }
              let r;
              try { r = callSync('serial.drain', { key, max: 65536 }); } catch (e) { reject(e); return; }
              if (r.data) { controller.enqueue(fromB64(r.data)); resolve(); }
              else if (r.closed) { controller.error(new g.DOMException('The device has been lost.', 'NetworkError')); resolve(); }
              else setTimer(tick, 10);
            };
            tick();
          });
        },
        cancel() { self._stop = true; },
      });
      this._writable = new g.WritableStream({
        write(chunk) { return call('serial.write', { key, data: toB64(chunk) }); },
      });
    }
    async close() {
      if (!this._readable) return;
      this._stop = true;
      this._readable = null; this._writable = null;
      await call('serial.close', { key: this[KEY] });
    }
    async forget() { this._stop = true; this._readable = null; this._writable = null; await call('serial.forget', { key: this[KEY] }); }
    async setSignals(s) { await call('serial.setSignals', Object.assign({ key: this[KEY] }, s || {})); }
    async getSignals() { return call('serial.getSignals', { key: this[KEY] }); }
  }
  const serialWrap = (info) => { let p = serialPorts.get(info.key); if (!p) { p = new SerialPort(info); serialPorts.set(info.key, p); } return p; };
  class Serial {
    constructor() { makeTarget(this, ['connect', 'disconnect']); }
    async getPorts() { return (await call('serial.getPorts')).map(serialWrap); }
    async requestPort(options) {
      return serialWrap(await call('serial.requestPort', { filters: (options && options.filters) || [] }));
    }
  }
  expose(Serial, 'Serial'); expose(SerialPort, 'SerialPort');
  const serial = new Serial();

  // =========================================================================
  // Web Bluetooth
  // =========================================================================
  const BT_NAMES = {
    generic_access: 0x1800, generic_attribute: 0x1801, device_information: 0x180a, heart_rate: 0x180d, battery_service: 0x180f,
    environmental_sensing: 0x181a, cycling_speed_and_cadence: 0x1816, running_speed_and_cadence: 0x1814, human_interface_device: 0x1812,
    device_name: 0x2a00, appearance: 0x2a01, battery_level: 0x2a19, heart_rate_measurement: 0x2a37, body_sensor_location: 0x2a38,
    heart_rate_control_point: 0x2a39, manufacturer_name_string: 0x2a29, model_number_string: 0x2a24, serial_number_string: 0x2a25,
    firmware_revision_string: 0x2a26, hardware_revision_string: 0x2a27, software_revision_string: 0x2a28,
  };
  function btUuid(v) {
    if (typeof v === 'number') return v.toString(16).padStart(8, '0') + '-0000-1000-8000-00805f9b34fb';
    if (typeof v !== 'string') throw new g.TypeError('Invalid Bluetooth UUID.');
    const s = v.toLowerCase();
    if (BT_NAMES[s] !== undefined) return btUuid(BT_NAMES[s]);
    if (/^[0-9a-f]{4}$/.test(s) || /^[0-9a-f]{8}$/.test(s)) return btUuid(parseInt(s, 16));
    if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(s)) return s;
    throw new g.TypeError("Invalid Bluetooth UUID '" + v + "'.");
  }
  const btChars = new Map();   // characteristic path -> object
  let btTimer = 0;
  function btPump() {
    btTimer = 0;
    let r;
    try { r = callSync('bluetooth.drain'); } catch (_) { r = { events: [] }; }
    for (const ev of r.events) {
      const c = btChars.get(ev.path);
      if (c) { c._value = dataView(ev.data); c.__fire('characteristicvaluechanged', {}); }
    }
    if (btChars.size) btTimer = setTimer(btPump, 15);
  }
  class BluetoothRemoteGATTCharacteristic {
    constructor(service, info) {
      hidden(this, '_path', info.path);
      hidden(this, '_value', null);
      makeTarget(this, ['characteristicvaluechanged']);
      this.service = service; this.uuid = info.uuid; this.properties = info.properties;
    }
    get value() { return this._value; }
    _ctx() { return { key: this.service.device[KEY], path: this._path }; }
    async readValue() {
      this.service.device.gatt._need();
      this._value = dataView((await call('bluetooth.readValue', this._ctx())).data);
      this.__fire('characteristicvaluechanged', {});
      return this._value;
    }
    async writeValue(v) { return this.writeValueWithResponse(v); }
    async writeValueWithResponse(v) { this.service.device.gatt._need(); await call('bluetooth.writeValue', Object.assign(this._ctx(), { data: toB64(v), withResponse: true })); }
    async writeValueWithoutResponse(v) { this.service.device.gatt._need(); await call('bluetooth.writeValue', Object.assign(this._ctx(), { data: toB64(v), withResponse: false })); }
    async startNotifications() {
      this.service.device.gatt._need();
      await call('bluetooth.startNotifications', this._ctx());
      btChars.set(this._path, this);
      if (!btTimer) btTimer = setTimer(btPump, 15);
      return this;
    }
    async stopNotifications() { await call('bluetooth.stopNotifications', this._ctx()); btChars.delete(this._path); return this; }
  }
  class BluetoothRemoteGATTService {
    constructor(device, info) { hidden(this, '_path', info.path); this.device = device; this.uuid = info.uuid; this.isPrimary = info.isPrimary; }
    async getCharacteristics(uuid) {
      this.device.gatt._need();
      const list = await call('bluetooth.characteristics', { key: this.device[KEY], servicePath: this._path, uuid: uuid === undefined ? undefined : btUuid(uuid) });
      if (uuid !== undefined && !list.length) throw new g.DOMException('No characteristics matching UUID ' + btUuid(uuid) + ' found in Service.', 'NotFoundError');
      return list.map((c) => new BluetoothRemoteGATTCharacteristic(this, c));
    }
    async getCharacteristic(uuid) { return (await this.getCharacteristics(uuid))[0]; }
  }
  class BluetoothRemoteGATTServer {
    constructor(device) { this.device = device; hidden(this, '_up', false); }
    get connected() { return this._up; }
    _need() { if (!this._up) throw new g.DOMException('GATT Server is disconnected. Cannot perform GATT operations.', 'NetworkError'); }
    async connect() { await call('bluetooth.connect', { key: this.device[KEY] }); this._up = true; return this; }
    disconnect() {
      if (!this._up) return;
      this._up = false;
      for (const [p, c] of btChars) if (c.service.device === this.device) btChars.delete(p);
      call('bluetooth.disconnect', { key: this.device[KEY] }).catch(() => {});
      this.device.__fire('gattserverdisconnected', {});
    }
    async getPrimaryServices(uuid) {
      this._need();
      const list = await call('bluetooth.services', { key: this.device[KEY], uuid: uuid === undefined ? undefined : btUuid(uuid) });
      if (uuid !== undefined && !list.length) throw new g.DOMException('No Services matching UUID ' + btUuid(uuid) + ' found in Device.', 'NotFoundError');
      return list.map((s) => new BluetoothRemoteGATTService(this.device, s));
    }
    async getPrimaryService(uuid) { return (await this.getPrimaryServices(uuid))[0]; }
  }
  class BluetoothDevice {
    constructor(info) {
      hidden(this, KEY, info.key);
      makeTarget(this, ['gattserverdisconnected', 'advertisementreceived']);
      this.id = info.id; this.name = info.name || null;
      this.gatt = new BluetoothRemoteGATTServer(this);
      this.watchingAdvertisements = false;
    }
    async forget() { this.gatt.disconnect(); await call('bluetooth.forget', { key: this[KEY] }); }
    async watchAdvertisements() { throw new g.DOMException('Advertisement watching is not supported.', 'NotSupportedError'); }
    unwatchAdvertisements() {}
  }
  const btDevices = new Map();
  const btWrap = (info) => { let d = btDevices.get(info.key); if (!d) { d = new BluetoothDevice(info); btDevices.set(info.key, d); } return d; };
  class Bluetooth {
    constructor() { makeTarget(this, ['availabilitychanged', 'advertisementreceived']); }
    async getAvailability() { return (await call('bluetooth.getAvailability')).available; }
    async getDevices() { return (await call('bluetooth.getDevices')).map(btWrap); }
    async requestDevice(options) {
      options = options || {};
      const hasFilters = Array.isArray(options.filters) && options.filters.length > 0;
      if (hasFilters === !!options.acceptAllDevices) throw new g.TypeError("Failed to execute 'requestDevice' on 'Bluetooth': Either 'filters' should be present or 'acceptAllDevices' should be true, but not both.");
      const filters = (options.filters || []).map((f) => {
        const out = {};
        if (f.services) out.services = f.services.map(btUuid);
        if (f.name !== undefined) out.name = String(f.name);
        if (f.namePrefix !== undefined) out.namePrefix = String(f.namePrefix);
        if (!out.services && out.name === undefined && out.namePrefix === undefined) throw new g.TypeError('A filter must restrict the devices in some way.');
        return out;
      });
      return btWrap(await call('bluetooth.requestDevice', {
        filters, acceptAllDevices: !!options.acceptAllDevices, optionalServices: (options.optionalServices || []).map(btUuid),
      }));
    }
  }
  for (const [C, n] of [[Bluetooth, 'Bluetooth'], [BluetoothDevice, 'BluetoothDevice'], [BluetoothRemoteGATTServer, 'BluetoothRemoteGATTServer'],
    [BluetoothRemoteGATTService, 'BluetoothRemoteGATTService'], [BluetoothRemoteGATTCharacteristic, 'BluetoothRemoteGATTCharacteristic']]) expose(C, n);
  const bluetooth = new Bluetooth();

  // =========================================================================
  // Web MIDI. Instances borrow the prototypes of the native MIDI interfaces
  // (own data properties shadow their accessors) and carry their own event code.
  // =========================================================================
  const midiProto = (name, fallback) => (typeof g[name] === 'function' ? g[name].prototype : fallback);
  const midiPorts = new Map();       // port id -> port object
  let midiTimer = 0;
  function midiPump() {
    midiTimer = 0;
    let r;
    try { r = callSync('midi.drain'); } catch (_) { r = { messages: [] }; }
    for (const m of r.messages) {
      const p = midiPorts.get(m.port);
      if (p && p.connection === 'open') p.__fire('midimessage', { data: fromB64(m.data), receivedTime: m.timestamp / 1000 }, g.MIDIMessageEvent);
    }
    for (const p of midiPorts.values()) if (p.type === 'input' && p.connection === 'open') { midiTimer = setTimer(midiPump, 4); break; }
  }
  function makePort(info, type, access) {
    const p = Object.create(midiProto(type === 'input' ? 'MIDIInput' : 'MIDIOutput', Object.prototype));
    makeTarget(p, type === 'input' ? ['midimessage', 'statechange'] : ['statechange']);
    setOwn(p, { id: info.id, manufacturer: info.manufacturer || '', name: info.name, type, version: info.version || '', state: 'connected', connection: 'closed' });
    const open = async () => {
      if (p.connection === 'open') return p;
      await call('midi.open', { id: info.id, type });
      p.connection = 'open';
      if (type === 'input') { midiPorts.set(info.id, p); if (!midiTimer) midiTimer = setTimer(midiPump, 4); }
      p.__fire('statechange', { port: p }, g.MIDIConnectionEvent); access.__fire('statechange', { port: p }, g.MIDIConnectionEvent);
      return p;
    };
    hidden(p, 'open', open);
    hidden(p, 'close', async () => {
      if (p.connection !== 'open') return p;
      await call('midi.close', { id: info.id });
      p.connection = 'closed'; midiPorts.delete(info.id);
      p.__fire('statechange', { port: p }, g.MIDIConnectionEvent);
      return p;
    });
    if (type === 'input') {
      // Per spec, setting onmidimessage opens the port implicitly.
      const d = Object.getOwnPropertyDescriptor(p, 'onmidimessage');
      define(p, 'onmidimessage', { get: d.get, set(v) { d.set(v); if (v) open().catch(() => {}); }, enumerable: true, configurable: true });
    } else {
      hidden(p, 'send', function (data, timestamp) {
        const bytes = Array.from(data);
        if (!bytes.length || bytes[0] < 0x80) throw new g.TypeError('Invalid MIDI message.');
        return call('midi.send', { id: info.id, data: toB64(new Uint8Array(bytes)) }).then(() => undefined);
      });
      hidden(p, 'clear', function () {});
    }
    return p;
  }
  class MIDIPortMap extends Map {}
  async function requestMIDIAccess(options) {
    options = options || {};
    const r = await call('midi.request', { sysex: !!options.sysex, software: !!options.software });
    const access = Object.create(midiProto('MIDIAccess', Object.prototype));
    makeTarget(access, ['statechange']);
    const inputs = new MIDIPortMap(), outputs = new MIDIPortMap();
    for (const i of r.inputs) inputs.set(i.id, makePort(i, 'input', access));
    for (const o of r.outputs) outputs.set(o.id, makePort(o, 'output', access));
    setOwn(access, { inputs, outputs, sysexEnabled: !!options.sysex });
    // Hot-plug: compare the port list once a second while someone listens.
    const watch = () => {
      if (access.__listens('statechange')) {
        try {
          const now = callSync('midi.ports');
          for (const [list, map, type] of [[now.inputs, inputs, 'input'], [now.outputs, outputs, 'output']]) {
            const ids = new Set(list.map((x) => x.id));
            for (const info of list) if (!map.has(info.id)) { const p = makePort(info, type, access); map.set(info.id, p); access.__fire('statechange', { port: p }, g.MIDIConnectionEvent); }
            for (const [id, p] of map) if (!ids.has(id)) { p.state = 'disconnected'; p.connection = 'closed'; map.delete(id); midiPorts.delete(id); access.__fire('statechange', { port: p }, g.MIDIConnectionEvent); }
          }
        } catch (_) { /* permission revoked or MIDI unavailable */ }
      }
      setTimer(watch, 1000);
    };
    setTimer(watch, 1000);
    return access;
  }

  // =========================================================================
  // Gamepad
  // =========================================================================
  const nativeGetGamepads = g.Navigator && g.Navigator.prototype.getGamepads;
  const padProto = typeof g.Gamepad === 'function' ? g.Gamepad.prototype : Object.prototype;
  const buttonProto = typeof g.GamepadButton === 'function' ? g.GamepadButton.prototype : Object.prototype;
  let lastPads = [], padWatcher = 0, lastPadCall = 0;
  function makePad(p) {
    const pad = Object.create(padProto);
    const buttons = p.buttons.map((b) => setOwn(Object.create(buttonProto), { pressed: b.pressed, touched: b.touched, value: b.value }));
    for (const b of buttons) Object.freeze(b);
    setOwn(pad, {
      id: p.id, index: p.index, connected: true, timestamp: p.timestamp, mapping: p.mapping,
      axes: Object.freeze(p.axes.slice()), buttons: Object.freeze(buttons), vibrationActuator: null,
    });
    return pad;
  }
  function readPads() {
    try { return callSync('gamepad.snapshot').pads.map((p) => (p ? makePad(p) : null)); } catch (_) { return []; }
  }
  function watchPads() {
    padWatcher = 0;
    const now = readPads();
    const n = Math.max(now.length, lastPads.length);
    for (let i = 0; i < n; i++) {
      const a = lastPads[i] || null, b = now[i] || null;
      if (!a && b) g.dispatchEvent(makePadEvent('gamepadconnected', b));
      else if (a && !b) { const gone = Object.create(a); define(gone, 'connected', { value: false }); g.dispatchEvent(makePadEvent('gamepaddisconnected', gone)); }
    }
    lastPads = now;
    // Stop when the page has not asked for pads for 30 s and none are attached.
    if (Date.now() - lastPadCall < 30000 || now.some(Boolean)) padWatcher = setTimer(watchPads, 500);
  }
  function makePadEvent(type, pad) {
    try { return new g.GamepadEvent(type, { gamepad: pad }); } catch (_) {
      const ev = new g.Event(type); define(ev, 'gamepad', { value: pad }); return ev;
    }
  }
  function getGamepads() {
    // The native method still enforces permissions policy and document state.
    const base = nativeGetGamepads ? nativeGetGamepads.call(this) : [];
    lastPadCall = Date.now();
    if (!base || base.length === undefined) return base;
    const pads = readPads();
    if (!padWatcher) padWatcher = setTimer(watchPads, 500);
    lastPads = pads;
    return pads.slice();
  }

  // =========================================================================
  // WebXR. Inline sessions render through the page canvas with an identity
  // viewer pose (no head tracking without a headset). Immersive modes depend
  // on the native side (see aries-devices xr).
  // =========================================================================
  const point = (x, y, z, w) => (typeof g.DOMPointReadOnly === 'function' ? new g.DOMPointReadOnly(x, y, z, w) : { x, y, z, w });
  function quatMatrix(p, q) {
    const [x, y, z, w] = q;
    const m = new Float32Array(16);
    m[0] = 1 - 2 * (y * y + z * z); m[1] = 2 * (x * y + z * w); m[2] = 2 * (x * z - y * w);
    m[4] = 2 * (x * y - z * w); m[5] = 1 - 2 * (x * x + z * z); m[6] = 2 * (y * z + x * w);
    m[8] = 2 * (x * z + y * w); m[9] = 2 * (y * z - x * w); m[10] = 1 - 2 * (x * x + y * y);
    m[12] = p[0]; m[13] = p[1]; m[14] = p[2]; m[15] = 1;
    return m;
  }
  class XRRigidTransform {
    constructor(position, orientation) {
      const p = position ? [position.x || 0, position.y || 0, position.z || 0] : [0, 0, 0];
      const o = orientation ? [orientation.x || 0, orientation.y || 0, orientation.z || 0, orientation.w === undefined ? 1 : orientation.w] : [0, 0, 0, 1];
      const len = Math.hypot(o[0], o[1], o[2], o[3]) || 1;
      const q = o.map((v) => v / len);
      hidden(this, '_p', p); hidden(this, '_q', q);
      this.position = point(p[0], p[1], p[2], 1);
      this.orientation = point(q[0], q[1], q[2], q[3]);
      this.matrix = quatMatrix(p, q);
    }
    get inverse() {
      const [x, y, z, w] = this._q, qi = [-x, -y, -z, w], p = this._p;
      // Rotate -p by the inverse orientation.
      const m = quatMatrix([0, 0, 0], qi);
      const np = [-(m[0] * p[0] + m[4] * p[1] + m[8] * p[2]), -(m[1] * p[0] + m[5] * p[1] + m[9] * p[2]), -(m[2] * p[0] + m[6] * p[1] + m[10] * p[2])];
      return new XRRigidTransform({ x: np[0], y: np[1], z: np[2] }, { x: qi[0], y: qi[1], z: qi[2], w: qi[3] });
    }
  }
  class XRSpace {}
  class XRReferenceSpace extends XRSpace { constructor(type) { super(); hidden(this, '_type', type); } getOffsetReferenceSpace() { return new XRReferenceSpace(this._type); } }
  class XRViewport { constructor(x, y, w, h) { Object.assign(this, { x, y, width: w, height: h }); } }
  class XRView {
    constructor(eye, projection) { this.eye = eye; this.projectionMatrix = projection; this.transform = new XRRigidTransform(); this.recommendedViewportScale = null; }
    requestViewportScale() {}
  }
  class XRPose { constructor() { this.transform = new XRRigidTransform(); this.emulatedPosition = false; } }
  class XRViewerPose extends XRPose { constructor(views) { super(); this.views = views; } }
  class XRWebGLLayer {
    constructor(session, context, init) {
      if (session._ended) throw new g.DOMException('Session has ended.', 'InvalidStateError');
      this.antialias = !(init && init.antialias === false);
      this.ignoreDepthValues = false;
      this.framebuffer = null;               // inline layers draw to the canvas
      hidden(this, '_gl', context);
    }
    get framebufferWidth() { return this._gl.drawingBufferWidth; }
    get framebufferHeight() { return this._gl.drawingBufferHeight; }
    getViewport() { return new XRViewport(0, 0, this.framebufferWidth, this.framebufferHeight); }
    static getNativeFramebufferScaleFactor() { return 1; }
  }
  class XRRenderState {
    constructor(o) { this.depthNear = o.depthNear; this.depthFar = o.depthFar; this.inlineVerticalFieldOfView = o.fov; this.baseLayer = o.baseLayer; }
  }
  class XRFrame {
    constructor(session) { this.session = session; hidden(this, '_active', false); }
    getViewerPose(space) {
      if (!this._active) throw new g.DOMException('XRFrame access outside its animation frame callback.', 'InvalidStateError');
      const rs = this.session.renderState, layer = rs.baseLayer;
      const aspect = layer ? layer.framebufferWidth / Math.max(1, layer.framebufferHeight) : 1;
      const f = 1 / Math.tan((rs.inlineVerticalFieldOfView || Math.PI / 2) / 2), n = rs.depthNear, far = rs.depthFar;
      const m = new Float32Array(16);
      m[0] = f / aspect; m[5] = f; m[10] = (far + n) / (n - far); m[11] = -1; m[14] = (2 * far * n) / (n - far);
      return new XRViewerPose([new XRView('none', m)]);
    }
    getPose() { if (!this._active) throw new g.DOMException('XRFrame access outside its animation frame callback.', 'InvalidStateError'); return new XRPose(); }
  }
  class XRSession {
    constructor(mode, features) {
      makeTarget(this, ['end', 'visibilitychange', 'select', 'selectstart', 'selectend', 'inputsourceschange']);
      this.visibilityState = 'visible'; this.inputSources = []; this.environmentBlendMode = 'opaque'; this.interactionMode = 'screen-space';
      this.renderState = new XRRenderState({ depthNear: 0.1, depthFar: 1000, fov: Math.PI / 2, baseLayer: null });
      hidden(this, '_mode', mode); hidden(this, '_features', features); hidden(this, '_ended', false);
      hidden(this, '_cbs', new Map()); hidden(this, '_next', 1); hidden(this, '_raf', 0); hidden(this, '_frame', new XRFrame(this));
      hidden(this, '_pending', null);
    }
    updateRenderState(init) {
      if (this._ended) throw new g.DOMException('Session has ended.', 'InvalidStateError');
      const o = init || {}, rs = this.renderState;
      if (o.baseLayer && o.baseLayer._gl === undefined) throw new g.TypeError('Invalid baseLayer.');
      this.renderState = new XRRenderState({
        depthNear: o.depthNear !== undefined ? o.depthNear : rs.depthNear, depthFar: o.depthFar !== undefined ? o.depthFar : rs.depthFar,
        fov: o.inlineVerticalFieldOfView !== undefined ? o.inlineVerticalFieldOfView : rs.inlineVerticalFieldOfView,
        baseLayer: o.baseLayer !== undefined ? o.baseLayer : rs.baseLayer,
      });
    }
    async requestReferenceSpace(type) {
      if (this._ended) throw new g.DOMException('Session has ended.', 'InvalidStateError');
      if (type !== 'viewer' && !this._features.includes(type)) throw new g.DOMException("Reference space '" + type + "' is not supported.", 'NotSupportedError');
      return new XRReferenceSpace(type);
    }
    requestAnimationFrame(cb) {
      if (this._ended) throw new g.DOMException('Session has ended.', 'InvalidStateError');
      const h = this._next++;
      this._cbs.set(h, cb);
      if (!this._raf) this._raf = g.requestAnimationFrame((t) => this._tick(t));
      return h;
    }
    cancelAnimationFrame(h) { this._cbs.delete(h); }
    _tick(time) {
      this._raf = 0;
      const batch = Array.from(this._cbs.values());
      this._cbs.clear();
      this._frame._active = true;
      try { for (const cb of batch) { try { cb(time, this._frame); } catch (e) { report(e); } } } finally { this._frame._active = false; }
    }
    async end() {
      if (this._ended) throw new g.DOMException('Session has already ended.', 'InvalidStateError');
      this._ended = true; this._cbs.clear();
      if (this._raf) g.cancelAnimationFrame(this._raf);
      this.__fire('end', { session: this });
    }
  }
  class XRSystem {
    constructor() { makeTarget(this, ['devicechange']); }
    async isSessionSupported(mode) {
      if (mode !== 'inline' && mode !== 'immersive-vr' && mode !== 'immersive-ar') throw new g.TypeError("The provided value '" + mode + "' is not a valid enum value of type XRSessionMode.");
      return (await call('xr.isSessionSupported', { mode })).supported;
    }
    async requestSession(mode, init) {
      if (mode !== 'inline' && mode !== 'immersive-vr' && mode !== 'immersive-ar') throw new g.TypeError("The provided value '" + mode + "' is not a valid enum value of type XRSessionMode.");
      init = init || {};
      const r = await call('xr.requestSession', { mode, requiredFeatures: init.requiredFeatures || [], optionalFeatures: init.optionalFeatures || [] });
      return new XRSession(mode, r.enabledFeatures);
    }
  }
  for (const [C, n] of [[XRSystem, 'XRSystem'], [XRSession, 'XRSession'], [XRFrame, 'XRFrame'], [XRSpace, 'XRSpace'], [XRReferenceSpace, 'XRReferenceSpace'],
    [XRRigidTransform, 'XRRigidTransform'], [XRView, 'XRView'], [XRViewport, 'XRViewport'], [XRPose, 'XRPose'], [XRViewerPose, 'XRViewerPose'],
    [XRWebGLLayer, 'XRWebGLLayer'], [XRRenderState, 'XRRenderState']]) expose(C, n);
  const xr = new XRSystem();

  // =========================================================================
  // Install on Navigator.prototype
  // =========================================================================
  const NavProto = g.Navigator.prototype;
  const getter = (name, value) => define(NavProto, name, { get: { [name]() { return value; } }[name], enumerable: true, configurable: true });
  getter('usb', usb); getter('hid', hid); getter('serial', serial); getter('bluetooth', bluetooth); getter('xr', xr);
  define(NavProto, 'requestMIDIAccess', { value: requestMIDIAccess, writable: true, enumerable: true, configurable: true });
  if (nativeGetGamepads) define(NavProto, 'getGamepads', { value: getGamepads, writable: true, enumerable: true, configurable: true });
  for (const f of [requestMIDIAccess, getGamepads]) define(f, 'name', { value: f === getGamepads ? 'getGamepads' : 'requestMIDIAccess', configurable: true });
})
