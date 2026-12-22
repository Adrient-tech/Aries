//! `SpeechRecognition` / `webkitSpeechRecognition`, only when the machine has
//! a local recognizer. The interface is not defined at all unless the bridge
//! reports `recognition: true` (recorder + whisper.cpp or Vosk + a model, see
//! `aries-desktop-bridge::recognition`), so pages that feature-detect do not
//! offer a dead microphone button. Audio never leaves the machine.
//!
//! Behaviour: recording runs until `stop()`, `abort()` or the time limit; the
//! whole recording is then transcribed once, so there are no interim results and
//! `result` fires once with `isFinal: true`.

pub(super) const JS: &str = r####"
if (!secure || !caps.recognition || typeof global.SpeechRecognition === 'function') return;

class SpeechRecognitionAlternative {
  constructor(transcript, confidence) {
    Obj.defineProperties(this, { transcript: { value: transcript, enumerable: true }, confidence: { value: confidence, enumerable: true } });
  }
}
class SpeechRecognitionResult {
  constructor(alternatives, isFinal) {
    alternatives.forEach((alternative, index) => { this[index] = alternative; });
    Obj.defineProperties(this, { length: { value: alternatives.length }, isFinal: { value: isFinal, enumerable: true } });
  }
  item(index) { return this[index] || null; }
}
class SpeechRecognitionResultList {
  constructor(results) {
    results.forEach((result, index) => { this[index] = result; });
    Obj.defineProperty(this, 'length', { value: results.length });
  }
  item(index) { return this[index] || null; }
}
class SpeechRecognitionEvent extends Event {
  #resultIndex; #results;
  constructor(type, init) { super(type, init); this.#resultIndex = (init && init.resultIndex) || 0; this.#results = (init && init.results) || new SpeechRecognitionResultList([]); }
  get resultIndex() { return this.#resultIndex; }
  get results() { return this.#results; }
}
class SpeechRecognitionErrorEvent extends Event {
  #error; #message;
  constructor(type, init) { super(type, init); this.#error = (init && init.error) || 'aborted'; this.#message = (init && init.message) || ''; }
  get error() { return this.#error; }
  get message() { return this.#message; }
}
for (const [cls, name] of [[SpeechRecognitionAlternative, 'SpeechRecognitionAlternative'], [SpeechRecognitionResult, 'SpeechRecognitionResult'],
  [SpeechRecognitionResultList, 'SpeechRecognitionResultList'], [SpeechRecognitionEvent, 'SpeechRecognitionEvent'],
  [SpeechRecognitionErrorEvent, 'SpeechRecognitionErrorEvent']]) { tagged(cls, name); }

const HANDLERS = Symbol('handlers');
const EVENTS = ['audiostart', 'audioend', 'end', 'error', 'nomatch', 'result', 'soundstart', 'soundend', 'speechstart', 'speechend', 'start'];
class SpeechRecognition extends EventTarget {
  #ref = 0; #active = false; #aborted = false; #gotResult = false; #stop = [];
  constructor() {
    super();
    this.lang = ''; this.continuous = false; this.interimResults = false; this.maxAlternatives = 1; this.grammars = null;
  }
  #emit(event) {
    this.dispatchEvent(event);
    const handler = this[HANDLERS] && this[HANDLERS][event.type];
    if (typeof handler === 'function') { try { handler.call(this, event); } catch (error) { prelude_failed('recognition', error); } }
  }
  #end(errorKind, message) {
    for (const stop of this.#stop) stop();
    this.#stop = []; this.#active = false;
    if (errorKind) this.#emit(new SpeechRecognitionErrorEvent('error', { error: errorKind, message: message || '' }));
    this.#emit(new Event('audioend'));
    this.#emit(new Event('end'));
  }
  start() {
    if (this.#active) throw new DOMEx('recognition has already started.', 'InvalidStateError');
    const ref = nextRef();
    this.#ref = ref; this.#active = true; this.#aborted = false; this.#gotResult = false;
    this.#stop.push(listen('speech-recognition-start', ref, () => { this.#emit(new Event('audiostart')); this.#emit(new Event('start')); this.#emit(new Event('soundstart')); this.#emit(new Event('speechstart')); }));
    this.#stop.push(listen('speech-recognition-result', ref, (data) => {
      if (this.#aborted) return;
      this.#gotResult = true;
      this.#emit(new Event('speechend')); this.#emit(new Event('soundend'));
      const result = new SpeechRecognitionResult([new SpeechRecognitionAlternative(data.transcript, 1)], true);
      this.#emit(new SpeechRecognitionEvent('result', { resultIndex: 0, results: new SpeechRecognitionResultList([result]) }));
    }));
    this.#stop.push(listen('speech-recognition-end', ref, (data) => {
      if (data.error) this.#end(data.error === 'denied' ? 'not-allowed' : 'audio-capture', data.message);
      else if (this.#aborted) this.#end('aborted');
      else if (!this.#gotResult) this.#end('no-speech');
      else this.#end();
    }));
    run('recognition.start', { ref, lang: this.lang || global.document.documentElement.lang || 'en', maxMs: this.continuous ? 30000 : 15000 }).catch((error) => {
      this.#end(error.name === 'NotAllowedError' ? 'not-allowed' : 'service-not-allowed', error.message);
    });
  }
  stop() { if (this.#active) run('recognition.stop', { ref: this.#ref }).catch(() => {}); }
  abort() { if (this.#active) { this.#aborted = true; run('recognition.stop', { ref: this.#ref }).catch(() => {}); } }
}
for (const type of EVENTS) {
  Obj.defineProperty(SpeechRecognition.prototype, 'on' + type, {
    get() { return this[HANDLERS] ? this[HANDLERS][type] || null : null; },
    set(handler) { if (!this[HANDLERS]) Obj.defineProperty(this, HANDLERS, { value: {} }); this[HANDLERS][type] = typeof handler === 'function' ? handler : null; },
    configurable: true, enumerable: true,
  });
}
tagged(SpeechRecognition, 'SpeechRecognition');
for (const [name, cls] of [['SpeechRecognition', SpeechRecognition], ['webkitSpeechRecognition', SpeechRecognition],
  ['SpeechRecognitionEvent', SpeechRecognitionEvent], ['webkitSpeechRecognitionEvent', SpeechRecognitionEvent],
  ['SpeechRecognitionErrorEvent', SpeechRecognitionErrorEvent], ['SpeechRecognitionAlternative', SpeechRecognitionAlternative],
  ['SpeechRecognitionResult', SpeechRecognitionResult], ['SpeechRecognitionResultList', SpeechRecognitionResultList]]) { exposeGlobal(name, cls); }
"####;
