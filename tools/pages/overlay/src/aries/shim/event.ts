// Replaces @tauri-apps/api/event. Events arrive as window CustomEvents
// dispatched by aries-bridge.js; window.aries.on wraps that.
import "./core";

export type EventName = string;
export type Event<T> = { event: string; id: number; payload: T };
export type EventCallback<T> = (event: Event<T>) => void;
export type UnlistenFn = () => void;

export function listen<T>(name: string, callback: EventCallback<T>): Promise<UnlistenFn> {
  const off = window.aries.on(name, (payload) =>
    callback({ event: name, id: 0, payload: payload as T }),
  );
  return Promise.resolve(off);
}

export function once<T>(name: string, callback: EventCallback<T>): Promise<UnlistenFn> {
  let off: UnlistenFn = () => {};
  off = window.aries.on(name, (payload) => {
    off();
    callback({ event: name, id: 0, payload: payload as T });
  });
  return Promise.resolve(off);
}

export function emit(name: string, payload?: unknown): Promise<void> {
  // Page-local only: nothing in the internal pages emits to the host.
  window.dispatchEvent(new CustomEvent(name, { detail: payload }));
  return Promise.resolve();
}
