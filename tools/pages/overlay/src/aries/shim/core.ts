// Replaces @tauri-apps/api/core. Calls go to Aries through window.aries
// (defined by aries-bridge.js, which is loaded before this module).
declare global {
  interface Window {
    aries: {
      invoke(command: string, args?: Record<string, unknown>): Promise<unknown>;
      on(event: string, callback: (payload: unknown) => void): () => void;
    };
  }
}

export function invoke<T = unknown>(command: string, args?: Record<string, unknown>): Promise<T> {
  return window.aries.invoke(command, args) as Promise<T>;
}

export function convertFileSrc(path: string): string {
  return path;
}
