// Replaces @tauri-apps/api/window. An Aries internal page is a normal tab, so
// there is no window of its own to control; the caller still gets an object
// with the same shape so shared UI keeps working.
export type Window = ReturnType<typeof getCurrentWindow>;

export function getCurrentWindow() {
  const none = () => Promise.resolve();
  return {
    label: "main",
    minimize: none,
    toggleMaximize: none,
    close: none,
    isFullscreen: () => Promise.resolve(false),
    listen: (name: string, callback: (event: { payload: unknown }) => void) =>
      Promise.resolve(window.aries.on(name, (payload) => callback({ payload }))),
  };
}
