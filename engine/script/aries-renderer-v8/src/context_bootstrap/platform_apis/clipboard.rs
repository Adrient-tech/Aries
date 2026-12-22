//! The async Clipboard API on the real desktop clipboard.
//!
//! `readText`, `writeText`, `read` and `write` on `navigator.clipboard` are replaced.
//! Reading needs the `clipboard-read` permission (the site is asked once);
//! writing uses `clipboard-write`, which is granted by default. Text, HTML and PNG
//! are supported. Limits: one MIME type per write (text/plain wins over text/html,
//! because neither wl-copy nor xclip can offer several targets), and only the first
//! `ClipboardItem` is written. The engine's own in-process copy is also updated so
//! paste into the page's own text fields keeps working.

pub(super) const JS: &str = r####"
const ClipboardClass = global.Clipboard;
if (typeof ClipboardClass !== 'function' || !secure || !caps.clipboard) return;
const proto = ClipboardClass.prototype;
const original = { writeText: proto.writeText, write: proto.write };

function need(name, message) {
  return run('perm.request', { name }).then((state) => {
    if (state !== 'granted') throw new DOMEx(message, 'NotAllowedError');
  });
}
function blobBytes(blob) { return blob.arrayBuffer().then((buffer) => new Uint8Array(buffer)); }

defMethod(proto, 'readText', function readText() {
  return need('clipboard-read', 'Read permission denied.')
    .then(() => run('clipboard.read'))
    .then((reply) => {
      const entry = reply.items.find((item) => item.type === 'text/plain');
      return entry ? utf8d.decode(b64ToBytes(entry.base64)) : '';
    });
});
defMethod(proto, 'writeText', function writeText(data) {
  if (arguments.length < 1) return P.reject(new TypeError("Failed to execute 'writeText' on 'Clipboard': 1 argument required, but only 0 present."));
  const text = String(data);
  try { P.resolve(original.writeText.call(this, text)).catch(() => {}); } catch (error) {}
  return need('clipboard-write', 'Write permission denied.')
    .then(() => run('clipboard.write', { items: [{ type: 'text/plain', base64: bytesToB64(utf8.encode(text)) }] }));
});
defMethod(proto, 'read', function read() {
  return need('clipboard-read', 'Read permission denied.')
    .then(() => run('clipboard.read'))
    .then((reply) => {
      if (!reply.items.length) return [];
      const parts = {};
      for (const item of reply.items) parts[item.type] = new Blob([b64ToBytes(item.base64)], { type: item.type });
      return [new global.ClipboardItem(parts)];
    });
});
defMethod(proto, 'write', function write(items) {
  const list = items ? [...items] : [];
  if (list.length === 0) return P.reject(new TypeError("Failed to execute 'write' on 'Clipboard': The provided sequence is empty."));
  const item = list[0];
  try { P.resolve(original.write.call(this, items)).catch(() => {}); } catch (error) {}
  const wanted = item.types.filter((type) => type === 'text/plain' || type === 'text/html' || type === 'image/png');
  return need('clipboard-write', 'Write permission denied.')
    .then(() => P.all(wanted.map((type) => item.getType(type).then(blobBytes).then((bytes) => ({ type, base64: bytesToB64(bytes) })))))
    .then((entries) => {
      if (!entries.length) throw new DOMEx('No supported clipboard type (text/plain, text/html, image/png).', 'NotAllowedError');
      return run('clipboard.write', { items: entries });
    });
});
"####;
