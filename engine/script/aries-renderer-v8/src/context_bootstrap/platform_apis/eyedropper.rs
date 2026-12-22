//! EyeDropper. `open()` asks the desktop's colour picker through the
//! xdg-desktop-portal `Screenshot.PickColor` call, so the user picks any pixel
//! on screen and the page gets only the chosen colour. Needs a user gesture and
//! a desktop with a portal that implements PickColor (GNOME, KDE, wlroots with
//! xdg-desktop-portal-gtk/kde). The window-integrated magnifier of other
//! browsers is not reproduced; this uses the desktop's own picker.

pub(super) const JS: &str = r####"
if (!secure || !caps.picker || typeof global.EyeDropper === 'function') return;
function abortReason(signal) {
  return signal.reason !== undefined ? signal.reason : new DOMEx('The operation was aborted.', 'AbortError');
}
class EyeDropper {
  constructor() {}
  open(options) {
    const signal = options && options.signal;
    if (signal && signal.aborted) return P.reject(abortReason(signal));
    if (!activation()) return P.reject(new DOMEx('EyeDropper.open() requires a user gesture.', 'NotAllowedError'));
    return new P((resolve, reject) => {
      let settled = false;
      const onAbort = () => { if (!settled) { settled = true; reject(abortReason(signal)); } };
      if (signal) signal.addEventListener('abort', onAbort, { once: true });
      run('picker.color').then((reply) => {
        if (settled) return;
        settled = true;
        if (signal) signal.removeEventListener('abort', onAbort);
        resolve({ sRGBHex: reply.sRGBHex });
      }, (error) => {
        if (settled) return;
        settled = true;
        if (signal) signal.removeEventListener('abort', onAbort);
        reject(error);
      });
    });
  }
}
tagged(EyeDropper, 'EyeDropper');
exposeGlobal('EyeDropper', EyeDropper);
"####;
