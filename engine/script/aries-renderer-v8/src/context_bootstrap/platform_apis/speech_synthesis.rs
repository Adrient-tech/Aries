//! `speechSynthesis` through speech-dispatcher.
//!
//! The engine's `SpeechSynthesis` object accepts calls but never speaks. This
//! module replaces `speak`, `cancel`, `pause`, `resume`, `getVoices` and the state
//! flags. Voices come from the speech-dispatcher daemon (loaded on first use;
//! `voiceschanged` fires when they arrive, as in Chromium). Events: `start`, `end`,
//! `pause`, `resume`, `error` (canceled / synthesis-unavailable). `boundary` and
//! `mark` events are not produced because speech-dispatcher reports no word
//! positions. When the daemon is not running, `speak` fires `error` with
//! `synthesis-unavailable` and `getVoices()` stays empty.

pub(super) const JS: &str = r####"
const SS = global.SpeechSynthesis, SSU = global.SpeechSynthesisUtterance;
if (typeof SS !== 'function' || typeof SSU !== 'function' || !caps.speech) return;
const proto = SS.prototype;
const items = []; // { utterance, ref, started, startedAt }
let voices = [], voicesState = 'idle', paused = false, chain = P.resolve();
const voiceOf = new WeakMap();

// SSIP commands must reach the daemon in call order.
function enqueue(task) { chain = chain.then(task, task); return chain; }

function speechEvent(type, utterance, extra) {
  const init = Obj.assign({ utterance, charIndex: 0, charLength: 0, elapsedTime: 0, name: '' }, extra || {});
  const Ctor = type === 'error' ? global.SpeechSynthesisErrorEvent : global.SpeechSynthesisEvent;
  try { if (typeof Ctor === 'function') return new Ctor(type, init); } catch (error) {}
  return makeEvent(type, init);
}
function emit(item, type, extra) {
  const utterance = item.utterance;
  const event = speechEvent(type, utterance, Obj.assign({ elapsedTime: (global.performance.now() - (item.startedAt || global.performance.now())) / 1000 }, extra || {}));
  utterance.dispatchEvent(event);
  const handler = utterance['on' + type];
  if (typeof handler === 'function') { try { handler.call(utterance, event); } catch (error) { prelude_failed('speech', error); } }
}
function finish(item) {
  const at = items.indexOf(item);
  if (at >= 0) items.splice(at, 1);
  if (item.stop) for (const stop of item.stop) stop();
}

function loadVoices() {
  if (voicesState !== 'idle') return;
  voicesState = 'loading';
  run('speech.voices').then((reply) => {
    const VoiceProto = global.SpeechSynthesisVoice ? global.SpeechSynthesisVoice.prototype : Obj.prototype;
    voices = reply.voices.map((voice, index) => {
      const object = Obj.create(VoiceProto);
      Obj.defineProperties(object, {
        name: { value: voice.name, enumerable: true }, lang: { value: voice.lang.replace('_', '-'), enumerable: true },
        voiceURI: { value: voice.name, enumerable: true }, localService: { value: true, enumerable: true },
        default: { value: index === 0, enumerable: true },
      });
      return object;
    });
    voicesState = 'ready';
    const event = new Event('voiceschanged');
    global.speechSynthesis.dispatchEvent(event);
    const handler = global.speechSynthesis.onvoiceschanged;
    if (typeof handler === 'function') { try { handler.call(global.speechSynthesis, event); } catch (error) {} }
  }, () => { voicesState = 'failed'; });
}

defMethod(proto, 'getVoices', function getVoices() { loadVoices(); return voices.slice(); });
defGetter(proto, 'speaking', () => items.some((item) => item.started) && !paused);
defGetter(proto, 'pending', () => items.some((item) => !item.started));
defGetter(proto, 'paused', () => paused);

defMethod(proto, 'speak', function speak(utterance) {
  if (!(utterance instanceof SSU)) throw new TypeError("Failed to execute 'speak' on 'SpeechSynthesis': parameter 1 is not of type 'SpeechSynthesisUtterance'.");
  const ref = nextRef();
  const item = { utterance, ref, started: false, startedAt: 0, stop: [] };
  items.push(item);
  item.stop.push(listen('speech-start', ref, () => { item.started = true; item.startedAt = global.performance.now(); emit(item, 'start'); }));
  item.stop.push(listen('speech-end', ref, () => { finish(item); emit(item, 'end'); }));
  item.stop.push(listen('speech-cancel', ref, () => { finish(item); emit(item, 'error', { error: 'canceled' }); }));
  item.stop.push(listen('speech-pause', ref, () => emit(item, 'pause')));
  item.stop.push(listen('speech-resume', ref, () => emit(item, 'resume')));
  const voice = voiceOf.get(utterance);
  const request = { ref, text: utterance.text, lang: utterance.lang, voice: voice ? voice.name : '',
    rate: utterance.rate, pitch: utterance.pitch, volume: utterance.volume };
  enqueue(() => run('speech.speak', request)).catch((error) => {
    finish(item);
    emit(item, 'error', { error: error.name === 'NotSupportedError' ? 'synthesis-unavailable' : 'synthesis-failed' });
  });
});
defMethod(proto, 'cancel', function cancel() {
  paused = false;
  enqueue(() => run('speech.cancel')).catch(() => {});
});
defMethod(proto, 'pause', function pause() {
  if (!items.length) return;
  paused = true;
  enqueue(() => run('speech.pause')).catch(() => {});
});
defMethod(proto, 'resume', function resume() {
  if (!paused) return;
  paused = false;
  enqueue(() => run('speech.resume')).catch(() => {});
});

// `utterance.voice` must accept the voice objects created above.
Obj.defineProperty(SSU.prototype, 'voice', {
  get() { return voiceOf.get(this) || null; },
  set(value) {
    if (value === null || value === undefined) { voiceOf.delete(this); return; }
    if (typeof value !== 'object' || typeof value.name !== 'string') throw new TypeError("Failed to set the 'voice' property on 'SpeechSynthesisUtterance': The provided value is not of type 'SpeechSynthesisVoice'.");
    voiceOf.set(this, value);
  },
  configurable: true, enumerable: true,
});
"####;
