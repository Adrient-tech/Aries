//! Geolocation from the desktop (GeoClue2).
//!
//! The engine's `Geolocation` answers only from DevTools emulation. This module
//! wraps `getCurrentPosition`, `watchPosition` and `clearWatch`: each request
//! asks the engine first (so an emulated position still wins and a denied or
//! insecure state still reports code 1), and only when the engine has no
//! position, asks GeoClue2 after the site permission is granted. Watches poll
//! every 5 seconds and report when the position changes. `maximumAge` and
//! `enableHighAccuracy` are not used; GeoClue chooses the source.
//! Native position objects cannot be built from script, so a GeoClue result is an
//! object that inherits from `GeolocationPosition` with its values as own properties.

pub(super) const JS: &str = r####"
const GeoClass = global.Geolocation;
if (typeof GeoClass !== 'function' || !secure || !caps.geolocation) return;
const proto = GeoClass.prototype;
const originalGet = proto.getCurrentPosition, originalClear = proto.clearWatch;
const PositionProto = global.GeolocationPosition ? global.GeolocationPosition.prototype : Obj.prototype;
const CoordsProto = global.GeolocationCoordinates ? global.GeolocationCoordinates.prototype : Obj.prototype;
const ErrorProto = global.GeolocationPositionError ? global.GeolocationPositionError.prototype : Error.prototype;
const FIELDS = ['latitude', 'longitude', 'accuracy', 'altitude', 'altitudeAccuracy', 'heading', 'speed'];
const watches = new Map();
let watchSeq = 1000000;

function makePosition(data) {
  const coords = Obj.create(CoordsProto);
  for (const key of FIELDS) Obj.defineProperty(coords, key, { value: data[key], enumerable: true });
  Obj.defineProperty(coords, 'toJSON', { value() { const out = {}; for (const key of FIELDS) out[key] = data[key]; return out; } });
  const position = Obj.create(PositionProto);
  Obj.defineProperties(position, {
    coords: { value: coords, enumerable: true }, timestamp: { value: data.timestamp, enumerable: true },
    toJSON: { value() { return { coords: coords.toJSON(), timestamp: data.timestamp }; } },
  });
  return position;
}
function makeError(code, message) {
  const error = Obj.create(ErrorProto);
  Obj.defineProperties(error, { code: { value: code, enumerable: true }, message: { value: message, enumerable: true } });
  return error;
}
function codeFor(error) { return error.name === 'NotAllowedError' ? 1 : error.name === 'TimeoutError' ? 3 : 2; }
function call(fn, argument) { if (typeof fn === 'function') { try { fn(argument); } catch (error) { prelude_failed('geolocation', error); } } }

// Ask the engine (emulation / policy), then GeoClue.
function locate(self, options, onPosition, onError) {
  originalGet.call(self, onPosition, (engineError) => {
    if (engineError.code !== 2) { onError(engineError); return; }
    run('perm.request', { name: 'geolocation' })
      .then((state) => {
        if (state !== 'granted') throw new DOMEx('User denied Geolocation', 'NotAllowedError');
        const timeout = options && options.timeout > 0 && options.timeout !== Infinity ? options.timeout : 10000;
        return run('geo.position', { timeoutMs: timeout });
      })
      .then((data) => onPosition(makePosition(data)), (error) => onError(makeError(codeFor(error), error.message)));
  }, options);
}

defMethod(proto, 'getCurrentPosition', function getCurrentPosition(success, error, options) {
  if (typeof success !== 'function') return originalGet.call(this, success, error, options); // engine throws the right TypeError
  const self = this;
  locate(self, options, (position) => call(success, position), (failure) => call(error, failure));
});
defMethod(proto, 'watchPosition', function watchPosition(success, error, options) {
  if (typeof success !== 'function') return originalGet.call(this, success, error, options);
  const id = watchSeq++, self = this;
  const state = { timer: 0, last: '', lastError: 0, cancelled: false };
  watches.set(id, state);
  const tick = () => {
    if (state.cancelled) return;
    locate(self, options, (position) => {
      if (state.cancelled) return;
      state.lastError = 0;
      const key = position.coords.latitude + ',' + position.coords.longitude + ',' + position.coords.accuracy;
      if (key !== state.last) { state.last = key; call(success, position); }
      state.timer = sTimeout(tick, 5000);
    }, (failure) => {
      if (state.cancelled) return;
      if (failure.code !== state.lastError) { state.lastError = failure.code; call(error, failure); }
      if (failure.code === 1) { watches.delete(id); return; }
      state.timer = sTimeout(tick, 5000);
    });
  };
  tick();
  return id;
});
defMethod(proto, 'clearWatch', function clearWatch(id) {
  const state = watches.get(id);
  if (state) { state.cancelled = true; watches.delete(id); return; }
  return originalClear.call(this, id);
});
"####;
