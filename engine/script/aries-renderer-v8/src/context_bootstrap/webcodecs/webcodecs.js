(function (native, global) {
  'use strict';
  // WebCodecs on top of the engine's VideoFrame / AudioData / Encoded*Chunk and
  // the native codec table (webcodecs/native.rs). `native` is never reachable
  // from page script. Heavy work runs in microtasks after the caller returns.
  const { Promise, Uint8Array, Float32Array, DataView, Object, Symbol, TypeError } = global;
  const textDecoder = new global.TextDecoder();
  const registry = typeof global.FinalizationRegistry === 'function'
    ? new global.FinalizationRegistry((id) => { try { native('close', id); } catch (e) {} })
    : null;

  const domError = (name, message) => new global.DOMException(message, name);
  const define = (name, value) => {
    Object.defineProperty(value.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(global, name, { value, writable: true, configurable: true, enumerable: false });
  };

  class Reader {
    constructor(buffer) { this.view = new DataView(buffer); this.buffer = buffer; this.at = 0; }
    u8() { return this.view.getUint8(this.at++); }
    u32() { const v = this.view.getUint32(this.at, true); this.at += 4; return v; }
    f64() { const v = this.view.getFloat64(this.at, true); this.at += 8; return v; }
    blob() {
      const length = this.u32();
      const out = new Uint8Array(this.buffer.slice(this.at, this.at + length));
      this.at += length;
      return out;
    }
  }

  const handlerAttribute = (proto, type) => {
    const slot = new WeakMap();
    Object.defineProperty(proto, 'on' + type, {
      configurable: true,
      enumerable: true,
      get() { return slot.has(this) ? slot.get(this).handler : null; },
      set(handler) {
        let entry = slot.get(this);
        if (!entry) {
          entry = { handler: null };
          slot.set(this, entry);
          this.addEventListener(type, (event) => {
            if (typeof entry.handler === 'function') entry.handler.call(this, event);
          });
        }
        entry.handler = typeof handler === 'function' ? handler : null;
      },
    });
  };

  const checkInit = (init, name) => {
    if (init === null || typeof init !== 'object' ||
        typeof init.output !== 'function' || typeof init.error !== 'function') {
      throw new TypeError(`Failed to construct '${name}': output and error callbacks are required.`);
    }
  };
  const bufferBytes = (value) => {
    if (value === undefined || value === null) return null;
    if (value instanceof global.ArrayBuffer) return new Uint8Array(value.slice(0));
    if (global.ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength));
    }
    throw new TypeError('description must be a BufferSource.');
  };
  const chunkBytes = (chunk) => {
    const bytes = new Uint8Array(chunk.byteLength);
    chunk.copyTo(bytes);
    return bytes;
  };

  // One codec object: an ordered queue of async operations, an epoch that
  // invalidates work after reset(), and a native session handle.
  class Pipeline {
    constructor(owner) {
      this.owner = owner; this.id = 0; this.queue = []; this.running = false; this.epoch = 0;
      this.pendingFlushes = [];
    }
    open(id) { this.dropSession(); this.id = id; if (registry) registry.register(this.owner, id, this.owner); }
    dropSession() {
      if (this.id) {
        if (registry) registry.unregister(this.owner);
        try { native('close', this.id); } catch (e) {}
        this.id = 0;
      }
    }
    reset(error) {
      this.epoch++; this.queue.length = 0; this.dropSession();
      const flushes = this.pendingFlushes; this.pendingFlushes = [];
      for (const flush of flushes) flush.reject(error || domError('AbortError', 'Aborted due to reset()'));
    }
    push(job) {
      this.queue.push({ job, epoch: this.epoch });
      if (!this.running) { this.running = true; Promise.resolve().then(() => this.run()); }
    }
    async run() {
      while (this.queue.length) {
        const item = this.queue.shift();
        if (item.epoch !== this.epoch) continue;
        try { await item.job(); } catch (error) {
          if (item.epoch === this.epoch) this.owner._fail(error);
        }
      }
      this.running = false;
    }
  }

  const asDomError = (error, fallback) => {
    if (error instanceof global.DOMException) return error;
    return domError(fallback, String(error && error.message ? error.message : error));
  };

  // ------------------------------------------------------------------ base

  class Codec extends global.EventTarget {
    #state = 'unconfigured'; #queueSize = 0; #pipeline; #init; #kind;
    constructor(init, kind) {
      super(); checkInit(init, kind); this.#init = init; this.#kind = kind; this.#pipeline = new Pipeline(this);
    }
    get state() { return this.#state; }
    get _pipe() { return this.#pipeline; }
    get _init() { return this.#init; }
    _setState(state) { this.#state = state; }
    _needConfigured(method) {
      if (this.#state === 'closed') throw domError('InvalidStateError', `Cannot call '${method}' on a closed codec.`);
      if (this.#state !== 'configured') throw domError('InvalidStateError', `Cannot call '${method}' on an unconfigured codec.`);
    }
    _needOpen(method) {
      if (this.#state === 'closed') throw domError('InvalidStateError', `Cannot call '${method}' on a closed codec.`);
    }
    _queueChanged(delta) {
      this.#queueSize = Math.max(0, this.#queueSize + delta);
      if (delta < 0) Promise.resolve().then(() => this.dispatchEvent(new global.Event('dequeue')));
    }
    _size() { return this.#queueSize; }
    _emit(callback, ...args) {
      try { callback(...args); } catch (error) { try { global.reportError(error); } catch (e) {} }
    }
    _fail(error) {
      if (this.#state === 'closed') return;
      this.#state = 'closed'; this.#queueSize = 0;
      this.#pipeline.reset(domError('AbortError', 'codec closed'));
      this._emit(this.#init.error, asDomError(error, 'EncodingError'));
    }
    flush() {
      try { this._needConfigured('flush'); } catch (error) { return Promise.reject(error); }
      return new Promise((resolve, reject) => {
        this.#pipeline.pendingFlushes.push({ resolve, reject });
        this.#pipeline.push(async () => {
          const results = await this._flushNative();
          const entry = this.#pipeline.pendingFlushes.shift();
          if (entry) entry.resolve(undefined);
          return results;
        });
      });
    }
    reset() {
      this._needOpen('reset');
      this.#state = 'unconfigured'; this.#queueSize = 0; this.#pipeline.reset();
    }
    close() {
      if (this.#state === 'closed') return;
      this.#state = 'closed'; this.#queueSize = 0;
      this.#pipeline.reset(domError('AbortError', 'codec closed'));
    }
    get decodeQueueSize() { return this.#queueSize; }
    get encodeQueueSize() { return this.#queueSize; }
  };

  const support = (config, supported) => ({ supported, config });

  // ------------------------------------------------------------------ VideoDecoder

  class VideoDecoder extends Codec {
    #config = null;
    constructor(init) { super(init, 'VideoDecoder'); }
    get decodeQueueSize() { return this._size(); }
    static async isConfigSupported(config) {
      if (!config || typeof config.codec !== 'string' || !config.codec) throw new TypeError('codec is required.');
      const clone = { codec: config.codec };
      for (const key of ['codedWidth', 'codedHeight', 'displayAspectWidth', 'displayAspectHeight',
        'hardwareAcceleration', 'optimizeForLatency']) if (config[key] !== undefined) clone[key] = config[key];
      if (config.description !== undefined) clone.description = bufferBytes(config.description);
      return support(clone, native('videoDecoderSupported', 0, config.codec));
    }
    configure(config) {
      if (!config || typeof config.codec !== 'string' || !config.codec) throw new TypeError('codec is required.');
      if ((config.codedWidth === undefined) !== (config.codedHeight === undefined)) throw new TypeError('codedWidth and codedHeight go together.');
      this._needOpen('configure');
      const description = bufferBytes(config.description);
      this._setState('configured');
      this.#config = { codec: config.codec, w: config.codedWidth | 0, h: config.codedHeight | 0, description, latency: !!config.optimizeForLatency };
      this._pipe.push(async () => {
        const c = this.#config;
        let id;
        try { id = native('videoDecoderOpen', 0, c.codec, c.w, c.h, c.description, c.latency); } catch (error) {
          throw domError('NotSupportedError', error.message);
        }
        this._pipe.open(id);
      });
    }
    decode(chunk) {
      this._needConfigured('decode');
      if (!(chunk instanceof global.EncodedVideoChunk)) throw new TypeError('chunk must be an EncodedVideoChunk.');
      const bytes = chunkBytes(chunk), type = chunk.type, timestamp = chunk.timestamp;
      this._queueChanged(1);
      this._pipe.push(async () => {
        try {
          if (!this._pipe.id) return;
          const packed = native('videoDecode', this._pipe.id, bytes, timestamp, type === 'key');
          this._deliver(packed);
        } catch (error) {
          throw domError('EncodingError', error.message);
        } finally { this._queueChanged(-1); }
      });
    }
    _deliver(packed) {
      const reader = new Reader(packed);
      for (let n = reader.u32(); n > 0; n--) {
        const w = reader.u32(), h = reader.u32(), timestamp = reader.f64(), duration = reader.f64(), rgba = reader.blob();
        const init = { format: 'RGBA', codedWidth: w, codedHeight: h, timestamp };
        if (duration >= 0) init.duration = duration;
        this._emit(this._init.output, new global.VideoFrame(rgba, init));
      }
    }
    async _flushNative() {
      if (!this._pipe.id) return;
      try { this._deliver(native('flush', this._pipe.id)); } catch (error) { throw domError('EncodingError', error.message); }
    }
  }
  handlerAttribute(VideoDecoder.prototype, 'dequeue');

  // ------------------------------------------------------------------ AudioDecoder

  class AudioDecoder extends Codec {
    #config = null;
    constructor(init) { super(init, 'AudioDecoder'); }
    get decodeQueueSize() { return this._size(); }
    static async isConfigSupported(config) {
      if (!config || typeof config.codec !== 'string' || !config.codec) throw new TypeError('codec is required.');
      if (!(config.sampleRate > 0) || !(config.numberOfChannels > 0)) throw new TypeError('sampleRate and numberOfChannels are required.');
      const clone = { codec: config.codec, sampleRate: config.sampleRate, numberOfChannels: config.numberOfChannels };
      if (config.description !== undefined) clone.description = bufferBytes(config.description);
      return support(clone, native('audioDecoderSupported', 0, config.codec, config.sampleRate, config.numberOfChannels));
    }
    configure(config) {
      if (!config || typeof config.codec !== 'string' || !config.codec) throw new TypeError('codec is required.');
      if (!(config.sampleRate > 0) || !(config.numberOfChannels > 0)) throw new TypeError('sampleRate and numberOfChannels are required.');
      this._needOpen('configure');
      this._setState('configured');
      this.#config = { codec: config.codec, rate: config.sampleRate, channels: config.numberOfChannels, description: bufferBytes(config.description) };
      this._pipe.push(async () => {
        const c = this.#config;
        let id;
        try { id = native('audioDecoderOpen', 0, c.codec, c.rate, c.channels, c.description); } catch (error) {
          throw domError('NotSupportedError', error.message);
        }
        this._pipe.open(id);
      });
    }
    decode(chunk) {
      this._needConfigured('decode');
      if (!(chunk instanceof global.EncodedAudioChunk)) throw new TypeError('chunk must be an EncodedAudioChunk.');
      const bytes = chunkBytes(chunk), timestamp = chunk.timestamp;
      this._queueChanged(1);
      this._pipe.push(async () => {
        try {
          if (!this._pipe.id) return;
          this._deliver(native('audioDecode', this._pipe.id, bytes, timestamp));
        } catch (error) {
          throw domError('EncodingError', error.message);
        } finally { this._queueChanged(-1); }
      });
    }
    _deliver(packed) {
      const reader = new Reader(packed);
      for (let n = reader.u32(); n > 0; n--) {
        const sampleRate = reader.u32(), numberOfChannels = reader.u32(), numberOfFrames = reader.u32();
        const timestamp = reader.f64(), data = reader.blob();
        this._emit(this._init.output, new global.AudioData({ format: 'f32', sampleRate, numberOfFrames, numberOfChannels, timestamp, data }));
      }
    }
    async _flushNative() {
      if (!this._pipe.id) return;
      try { this._deliver(native('flush', this._pipe.id)); } catch (error) { throw domError('EncodingError', error.message); }
    }
  }
  handlerAttribute(AudioDecoder.prototype, 'dequeue');

  // ------------------------------------------------------------------ VideoEncoder

  class VideoEncoder extends Codec {
    #config = null;
    constructor(init) { super(init, 'VideoEncoder'); }
    get encodeQueueSize() { return this._size(); }
    static #check(config) {
      if (!config || typeof config.codec !== 'string' || !config.codec) throw new TypeError('codec is required.');
      if (!(config.width > 0) || !(config.height > 0)) throw new TypeError('width and height must be greater than zero.');
    }
    static async isConfigSupported(config) {
      VideoEncoder.#check(config);
      const clone = { codec: config.codec, width: config.width, height: config.height };
      for (const key of ['displayWidth', 'displayHeight', 'bitrate', 'framerate', 'hardwareAcceleration',
        'alpha', 'scalabilityMode', 'bitrateMode', 'latencyMode', 'contentHint', 'avc']) if (config[key] !== undefined) clone[key] = config[key];
      return support(clone, native('videoEncoderSupported', 0, config.codec, config.width, config.height));
    }
    configure(config) {
      VideoEncoder.#check(config);
      this._needOpen('configure');
      this._setState('configured');
      const c = this.#config = {
        codec: config.codec, width: config.width, height: config.height, bitrate: config.bitrate || 0,
        framerate: config.framerate || 0, realtime: config.latencyMode === 'realtime',
        annexb: !!(config.avc && config.avc.format === 'annexb'), sentConfig: false,
      };
      this._pipe.push(async () => {
        let id;
        try { id = native('videoEncoderOpen', 0, c.codec, c.width, c.height, c.bitrate, c.framerate, c.realtime, c.annexb); } catch (error) {
          throw domError('NotSupportedError', error.message);
        }
        this._pipe.open(id);
      });
    }
    encode(frame, options) {
      this._needConfigured('encode');
      if (!(frame instanceof global.VideoFrame)) throw new TypeError('frame must be a VideoFrame.');
      const rect = frame.visibleRect;
      if (!rect) throw domError('InvalidStateError', 'The VideoFrame is closed.');
      const width = rect.width, height = rect.height, timestamp = frame.timestamp;
      const duration = frame.duration === null || frame.duration === undefined ? -1 : frame.duration;
      const key = !!(options && options.keyFrame);
      // Copy now: the caller may close the frame right after encode() returns.
      const pixels = new Uint8Array(frame.allocationSize({ format: 'RGBA' }));
      const copied = frame.copyTo(pixels, { format: 'RGBA' });
      this._queueChanged(1);
      this._pipe.push(async () => {
        try {
          await copied;
          if (!this._pipe.id) return;
          this._deliver(native('videoEncode', this._pipe.id, pixels, width, height, timestamp, duration, key));
        } catch (error) {
          throw domError('EncodingError', error.message);
        } finally { this._queueChanged(-1); }
      });
    }
    _deliver(packed) {
      const c = this.#config, reader = new Reader(packed);
      for (let n = reader.u32(); n > 0; n--) {
        const timestamp = reader.f64(), duration = reader.f64(), key = reader.u8() === 1;
        const description = reader.blob(), data = reader.blob();
        const init = { type: key ? 'key' : 'delta', timestamp, data };
        if (duration >= 0) init.duration = duration;
        const chunk = new global.EncodedVideoChunk(init);
        let metadata;
        if (!c.sentConfig) {
          c.sentConfig = true;
          const decoderConfig = { codec: c.codec, codedWidth: c.width, codedHeight: c.height };
          if (description.length) decoderConfig.description = description.buffer;
          metadata = { decoderConfig };
        }
        this._emit(this._init.output, chunk, metadata);
      }
    }
    async _flushNative() {
      if (!this._pipe.id) return;
      try { this._deliver(native('flush', this._pipe.id)); } catch (error) { throw domError('EncodingError', error.message); }
      this.#config.sentConfig = false;
    }
  }
  handlerAttribute(VideoEncoder.prototype, 'dequeue');

  // ------------------------------------------------------------------ AudioEncoder

  class AudioEncoder extends Codec {
    #config = null;
    constructor(init) { super(init, 'AudioEncoder'); }
    get encodeQueueSize() { return this._size(); }
    static #check(config) {
      if (!config || typeof config.codec !== 'string' || !config.codec) throw new TypeError('codec is required.');
      if (!(config.sampleRate > 0) || !(config.numberOfChannels > 0)) throw new TypeError('sampleRate and numberOfChannels are required.');
    }
    static async isConfigSupported(config) {
      AudioEncoder.#check(config);
      const clone = { codec: config.codec, sampleRate: config.sampleRate, numberOfChannels: config.numberOfChannels };
      if (config.bitrate !== undefined) clone.bitrate = config.bitrate;
      return support(clone, native('audioEncoderSupported', 0, config.codec, config.sampleRate, config.numberOfChannels));
    }
    configure(config) {
      AudioEncoder.#check(config);
      this._needOpen('configure');
      this._setState('configured');
      const c = this.#config = { codec: config.codec, rate: config.sampleRate, channels: config.numberOfChannels, bitrate: config.bitrate || 0, sentConfig: false };
      this._pipe.push(async () => {
        let id;
        try { id = native('audioEncoderOpen', 0, c.codec, c.rate, c.channels, c.bitrate); } catch (error) {
          throw domError('NotSupportedError', error.message);
        }
        this._pipe.open(id);
      });
    }
    encode(data) {
      this._needConfigured('encode');
      if (!(data instanceof global.AudioData)) throw new TypeError('data must be an AudioData.');
      const rate = data.sampleRate, channels = data.numberOfChannels, timestamp = data.timestamp;
      // One interleaved f32 plane, converted from whatever format the data has.
      const samples = new Uint8Array(data.allocationSize({ planeIndex: 0, format: 'f32' }));
      data.copyTo(samples, { planeIndex: 0, format: 'f32' });
      this._queueChanged(1);
      this._pipe.push(async () => {
        try {
          if (!this._pipe.id) return;
          this._deliver(native('audioEncode', this._pipe.id, samples, rate, channels, timestamp));
        } catch (error) {
          throw domError('EncodingError', error.message);
        } finally { this._queueChanged(-1); }
      });
    }
    _deliver(packed) {
      const c = this.#config, reader = new Reader(packed);
      for (let n = reader.u32(); n > 0; n--) {
        const timestamp = reader.f64(), duration = reader.f64();
        const description = reader.blob(), data = reader.blob();
        const init = { type: 'key', timestamp, data };
        if (duration >= 0) init.duration = duration;
        const chunk = new global.EncodedAudioChunk(init);
        let metadata;
        if (!c.sentConfig) {
          c.sentConfig = true;
          const decoderConfig = { codec: c.codec, sampleRate: c.rate, numberOfChannels: c.channels };
          if (description.length) decoderConfig.description = description.buffer;
          metadata = { decoderConfig };
        }
        this._emit(this._init.output, chunk, metadata);
      }
    }
    async _flushNative() {
      if (!this._pipe.id) return;
      try { this._deliver(native('flush', this._pipe.id)); } catch (error) { throw domError('EncodingError', error.message); }
      this.#config.sentConfig = false;
    }
  }
  handlerAttribute(AudioEncoder.prototype, 'dequeue');

  // ------------------------------------------------------------------ ImageDecoder
  // Every frame of GIF, animated WebP and APNG is decoded natively (composited
  // onto the full canvas). decode({frameIndex}) hands out one frame as a
  // VideoFrame whose timestamp/duration follow the delays declared by the file.

  const imageSessions = new WeakMap();   // ImageDecoder -> { id, frames, ... }
  const imageTrackOwner = new WeakMap(); // ImageTrack -> ImageDecoder

  class ImageTrack {
    constructor(token, decoder) {
      if (token !== imageTrackToken) throw new TypeError('Illegal constructor');
      imageTrackOwner.set(this, decoder);
    }
    get animated() { const s = imageSessions.get(imageTrackOwner.get(this)); return !!s && s.animated; }
    get frameCount() { const s = imageSessions.get(imageTrackOwner.get(this)); return s ? s.frames.length : 0; }
    get repetitionCount() { const s = imageSessions.get(imageTrackOwner.get(this)); return s ? s.repetition : 0; }
    get selected() { const s = imageSessions.get(imageTrackOwner.get(this)); return !!s && s.selected; }
    set selected(value) {
      const s = imageSessions.get(imageTrackOwner.get(this));
      if (s) s.selected = !!value;
    }
  }
  const imageTrackToken = Symbol('image-track');

  class ImageTrackList {
    #ready; #owner;
    constructor(token, owner, ready) {
      if (token !== imageTrackToken) throw new TypeError('Illegal constructor');
      this.#owner = owner;
      this.#ready = ready;
    }
    get ready() { return this.#ready; }
    get length() { const s = imageSessions.get(this.#owner); return s ? 1 : 0; }
    get selectedIndex() { const s = imageSessions.get(this.#owner); return s && s.selected ? 0 : -1; }
    get selectedTrack() { const s = imageSessions.get(this.#owner); return s && s.selected ? this[0] : null; }
  }

  class ImageDecoder {
    #type; #closed = false; #completed; #loading; #tracks; #complete = false; #epoch = 0;
    constructor(init) {
      if (!init || typeof init !== 'object' || init.data === undefined) throw new TypeError('data is required.');
      if (typeof init.type !== 'string' || !init.type) throw new TypeError('type is required.');
      if (!native('imageTypeSupported', 0, init.type)) throw domError('NotSupportedError', `Unsupported image type ${init.type}`);
      this.#type = init.type;
      this.#loading = ImageDecoder.#load(init.data).then((bytes) => {
        if (this.#closed) throw domError('AbortError', 'The ImageDecoder was closed.');
        let packed;
        try { packed = native('imageOpen', 0, bytes); } catch (error) {
          throw domError('EncodingError', error.message);
        }
        const reader = new Reader(packed);
        const id = reader.u32(), width = reader.u32(), height = reader.u32(), count = reader.u32();
        const repetition = reader.f64();
        const animated = reader.u8() === 1;
        reader.blob();
        const frames = [];
        for (let i = 0; i < count; i++) frames.push({ timestamp: reader.f64(), duration: reader.f64() });
        const session = {
          id, width, height, frames, animated, selected: true,
          repetition: repetition < 0 ? Infinity : repetition,
        };
        imageSessions.set(this, session);
        if (registry) registry.register(this, id, this);
        this.#complete = true;
      });
      this.#completed = this.#loading;
      this.#tracks = new ImageTrackList(imageTrackToken, this, this.#loading.then(() => {
        Object.defineProperty(this.#tracks, 0, { value: new ImageTrack(imageTrackToken, this), enumerable: true });
      }));
      this.#loading.catch(() => { });
      this.#tracks.ready.catch(() => { });
    }
    static async #load(data) {
      if (data instanceof global.ReadableStream) {
        const reader = data.getReader(), parts = [];
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          parts.push(bufferBytes(value));
        }
        let total = 0; for (const part of parts) total += part.length;
        const out = new Uint8Array(total); let at = 0;
        for (const part of parts) { out.set(part, at); at += part.length; }
        return out;
      }
      return bufferBytes(data);
    }
    static async isTypeSupported(type) { return native('imageTypeSupported', 0, String(type)); }
    get type() { return this.#type; }
    get complete() { return this.#complete; }
    get completed() { return this.#completed; }
    get tracks() { return this.#tracks; }
    async decode(options) {
      if (this.#closed) throw domError('InvalidStateError', 'The ImageDecoder is closed.');
      const epoch = this.#epoch;
      await this.#loading;
      if (this.#closed || epoch !== this.#epoch) throw domError('AbortError', 'The decode was aborted.');
      const session = imageSessions.get(this);
      const index = options && options.frameIndex !== undefined ? Number(options.frameIndex) >>> 0 : 0;
      if (!session.selected) throw domError('InvalidStateError', 'No track is selected.');
      if (index >= session.frames.length) throw new global.RangeError('frameIndex is out of range.');
      const rgba = new Uint8Array(native('imageFrame', session.id, index));
      const frame = session.frames[index];
      const init = { format: 'RGBA', codedWidth: session.width, codedHeight: session.height, timestamp: frame.timestamp };
      if (frame.duration > 0) init.duration = frame.duration;
      return { image: new global.VideoFrame(rgba, init), complete: true };
    }
    reset() { this.#epoch++; }
    close() {
      if (this.#closed) return;
      this.#closed = true;
      this.#epoch++;
      const session = imageSessions.get(this);
      if (session) {
        if (registry) registry.unregister(this);
        try { native('close', session.id); } catch (e) {}
        imageSessions.delete(this);
      }
    }
  }

  for (const [name, value] of [
    ['VideoDecoder', VideoDecoder], ['AudioDecoder', AudioDecoder],
    ['VideoEncoder', VideoEncoder], ['AudioEncoder', AudioEncoder],
    ['ImageDecoder', ImageDecoder], ['ImageTrack', ImageTrack], ['ImageTrackList', ImageTrackList],
  ]) define(name, value);
})
