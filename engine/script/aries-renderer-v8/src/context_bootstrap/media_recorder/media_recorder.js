(function (native, global) {
  'use strict';
  // MediaRecorder over the native recorder (media_recorder/native.rs).
  // Video comes from canvas capture tracks (`track.canvas`, sampled at the
  // capture rate) or from MediaStreamTrackProcessor when the page has it;
  // audio needs MediaStreamTrackProcessor. Timestamps are microseconds.
  const { Object, Symbol, TypeError, Uint8Array } = global;
  const domError = (name, message) => new global.DOMException(message, name);
  const now = () => global.performance.now() * 1000;

  const handlerAttribute = (proto, type) => {
    const slot = new WeakMap();
    Object.defineProperty(proto, 'on' + type, {
      configurable: true, enumerable: true,
      get() { return slot.has(this) ? slot.get(this).handler : null; },
      set(handler) {
        let entry = slot.get(this);
        if (!entry) {
          entry = { handler: null }; slot.set(this, entry);
          this.addEventListener(type, (event) => { if (typeof entry.handler === 'function') entry.handler.call(this, event); });
        }
        entry.handler = typeof handler === 'function' ? handler : null;
      },
    });
  };

  const registry = typeof global.FinalizationRegistry === 'function'
    ? new global.FinalizationRegistry((id) => { try { native('close', id); } catch (e) {} }) : null;

  const withDefaults = (mime) => (mime === undefined ? '' : String(mime));

  class MediaRecorder extends global.EventTarget {
    #stream; #options; #state = 'inactive'; #id = 0; #mime; #timer = 0; #sources = [];
    #pausedAt = 0; #pausedTotal = 0; #opening = null; #videoInfo = null; #audioInfo = null;
    constructor(stream, options) {
      super();
      if (!(stream instanceof global.MediaStream)) throw new TypeError("Failed to construct 'MediaRecorder': parameter 1 is not of type 'MediaStream'.");
      options = options || {};
      const mime = withDefaults(options.mimeType);
      if (mime && !native('supported', 0, mime)) {
        throw domError('NotSupportedError', `MIME type ${mime} is not supported.`);
      }
      this.#stream = stream; this.#options = options; this.#mime = mime;
    }
    static isTypeSupported(type) { return !!type && native('supported', 0, String(type)); }
    get stream() { return this.#stream; }
    get state() { return this.#state; }
    get mimeType() { return this.#id ? native('mimeType', this.#id) : this.#mime; }
    get videoBitsPerSecond() { return this.#options.videoBitsPerSecond || 0; }
    get audioBitsPerSecond() { return this.#options.audioBitsPerSecond || 0; }
    get audioBitrateMode() { return 'variable'; }

    #fire(type, init) {
      const event = type === 'dataavailable' ? new global.BlobEvent(type, init) : new global.Event(type);
      this.dispatchEvent(event);
    }
    #error(error) {
      this.#teardown(false);
      this.#state = 'inactive';
      const event = new global.Event('error');
      Object.defineProperty(event, 'error', { value: error instanceof global.DOMException ? error : domError('EncodingError', String(error && error.message || error)) });
      this.dispatchEvent(event);
      this.#fire('stop');
    }
    #emit(bytes) {
      if (!bytes || !bytes.byteLength) return;
      const mime = this.#id ? native('mimeType', this.#id) : this.#mime;
      this.#fire('dataavailable', { data: new global.Blob([bytes], { type: mime }) });
    }
    #teardown(finish) {
      global.clearInterval(this.#timer); this.#timer = 0;
      for (const source of this.#sources) source.stop();
      this.#sources = [];
      if (this.#id) {
        if (registry) registry.unregister(this);
        native('close', this.#id); this.#id = 0;
      }
    }
    #clock() { return now() - this.#pausedTotal; }

    // Sampling a canvas capture track.
    #canvasSource(track) {
      const canvas = track.canvas;
      const fps = (track.getSettings && track.getSettings().frameRate) || 30;
      const timer = global.setInterval(() => {
        if (this.#state !== 'recording' || !this.#id) return;
        let frame;
        try {
          frame = new global.VideoFrame(canvas, { timestamp: this.#clock() });
          const rect = frame.visibleRect, rgba = new Uint8Array(frame.allocationSize({ format: 'RGBA' }));
          const timestamp = frame.timestamp;
          frame.copyTo(rgba, { format: 'RGBA' }).then(() => {
            frame.close();
            if (this.#state === 'inactive' || !this.#id) return;
            try { native('pushVideo', this.#id, rgba, rect.width, rect.height, timestamp); } catch (e) { this.#error(e); }
          }, (e) => { frame.close(); this.#error(e); });
        } catch (error) { if (frame) frame.close(); this.#error(error); }
      }, Math.max(4, Math.round(1000 / fps)));
      return { stop: () => global.clearInterval(timer), size: [canvas.width & ~1, canvas.height & ~1], fps };
    }

    // Reading frames or sound through a MediaStreamTrackProcessor.
    #processorSource(track, kind) {
      const processor = new global.MediaStreamTrackProcessor({ track });
      const reader = processor.readable.getReader();
      let stopped = false;
      (async () => {
        for (;;) {
          const { done, value } = await reader.read();
          if (done || stopped) { if (value) value.close(); break; }
          try {
            if (this.#state !== 'recording' || !this.#id) { value.close(); continue; }
            if (kind === 'video') {
              const rect = value.visibleRect, rgba = new Uint8Array(value.allocationSize({ format: 'RGBA' }));
              const timestamp = this.#clock();
              await value.copyTo(rgba, { format: 'RGBA' });
              native('pushVideo', this.#id, rgba, rect.width, rect.height, timestamp);
            } else {
              const samples = new Uint8Array(value.allocationSize({ planeIndex: 0, format: 'f32' }));
              value.copyTo(samples, { planeIndex: 0, format: 'f32' });
              native('pushAudio', this.#id, samples, value.sampleRate, value.numberOfChannels, this.#clock());
            }
          } catch (error) { this.#error(error); break; } finally { value.close(); }
        }
      })();
      const settings = (track.getSettings && track.getSettings()) || {};
      return {
        stop: () => { stopped = true; reader.cancel().catch(() => { }); },
        size: [(settings.width || 640) & ~1, (settings.height || 480) & ~1], fps: settings.frameRate || 30,
        rate: settings.sampleRate || 48000, channels: settings.channelCount || 2,
      };
    }

    start(timeslice) {
      if (this.#state !== 'inactive') throw domError('InvalidStateError', 'The MediaRecorder is not inactive.');
      const tracks = this.#stream.getTracks().filter((t) => t.readyState === 'live');
      const canProcess = typeof global.MediaStreamTrackProcessor === 'function';
      let video = null, audio = null;
      const sources = [];
      for (const track of tracks) {
        if (track.kind === 'video' && !video) {
          if (track.canvas) { video = this.#canvasSource(track); sources.push(video); }
          else if (canProcess) { video = this.#processorSource(track, 'video'); sources.push(video); }
        } else if (track.kind === 'audio' && !audio && canProcess) {
          audio = this.#processorSource(track, 'audio'); sources.push(audio);
        }
      }
      if (!video && !audio) {
        for (const source of sources) source.stop();
        throw domError('NotSupportedError', 'The stream has no track Aries can record.');
      }
      let mime = this.#mime || (video ? 'video/webm' : 'audio/webm');
      try {
        this.#id = native('open', 0, mime, video ? video.size[0] : 0, video ? video.size[1] : 0,
          video ? video.fps : 0, this.#options.videoBitsPerSecond || this.#options.bitsPerSecond || 0,
          audio ? audio.rate : 0, audio ? audio.channels : 0, this.#options.audioBitsPerSecond || 0);
      } catch (error) {
        for (const source of sources) source.stop();
        throw domError('NotSupportedError', error.message);
      }
      if (registry) registry.register(this, this.#id, this);
      this.#sources = sources; this.#state = 'recording'; this.#pausedTotal = 0;
      if (timeslice !== undefined && timeslice > 0) {
        this.#timer = global.setInterval(() => {
          if (this.#id) this.#emit(new Uint8Array(native('take', this.#id)));
        }, timeslice);
      }
      Promise.resolve().then(() => this.#fire('start'));
    }
    stop() {
      if (this.#state === 'inactive') return;
      const id = this.#id;
      this.#state = 'inactive';
      let tail = null, failure = null;
      // Let queued frame copies land before the container is closed.
      Promise.resolve().then(() => Promise.resolve()).then(() => {
        try { if (id) tail = new Uint8Array(native('finish', id)); } catch (error) { failure = error; }
        this.#teardown(true);
        if (failure) { this.#state = 'inactive'; return this.#error(failure); }
        this.#emit(tail);
        this.#fire('stop');
      });
    }
    pause() {
      if (this.#state === 'inactive') throw domError('InvalidStateError', 'The MediaRecorder is inactive.');
      if (this.#state === 'paused') return;
      this.#state = 'paused'; this.#pausedAt = now();
      Promise.resolve().then(() => this.#fire('pause'));
    }
    resume() {
      if (this.#state === 'inactive') throw domError('InvalidStateError', 'The MediaRecorder is inactive.');
      if (this.#state === 'recording') return;
      this.#pausedTotal += now() - this.#pausedAt; this.#state = 'recording';
      Promise.resolve().then(() => this.#fire('resume'));
    }
    requestData() {
      if (this.#state === 'inactive') throw domError('InvalidStateError', 'The MediaRecorder is inactive.');
      if (this.#id) this.#emit(new Uint8Array(native('take', this.#id)));
    }
  }
  for (const type of ['dataavailable', 'start', 'stop', 'pause', 'resume', 'error']) handlerAttribute(MediaRecorder.prototype, type);
  Object.defineProperty(MediaRecorder.prototype, Symbol.toStringTag, { value: 'MediaRecorder', configurable: true });
  Object.defineProperty(global, 'MediaRecorder', { value: MediaRecorder, writable: true, configurable: true, enumerable: false });
})
