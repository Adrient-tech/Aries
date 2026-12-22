// Built-in PDF viewer. The document address comes in the page fragment
// (aries://pdf/#<encoded address>). The bytes are fetched by Aries itself
// (command pdf_fetch) because a page cannot read other sites' files.
// Rendering is pdf.js (Apache-2.0), copied to ./pdfjs/ by the build.
import * as pdfjs from "./pdfjs/pdf.min.js";

pdfjs.GlobalWorkerOptions.workerSrc = "./pdfjs/pdf.worker.min.js";
const msg = document.getElementById("msg");
const pages = document.getElementById("pages");
let scale = 1.25;
let doc = null;

function address() {
  try { return decodeURIComponent(location.hash.slice(1)); } catch { return ""; }
}

async function render() {
  pages.textContent = "";
  document.getElementById("zoom").textContent = Math.round((scale / 1.25) * 100) + "%";
  for (let n = 1; n <= doc.numPages; n++) {
    const page = await doc.getPage(n);
    const viewport = page.getViewport({ scale });
    const canvas = document.createElement("canvas");
    canvas.width = viewport.width;
    canvas.height = viewport.height;
    pages.appendChild(canvas);
    await page.render({ canvasContext: canvas.getContext("2d"), viewport }).promise;
  }
}

async function start() {
  const url = address();
  if (!url) { msg.textContent = "No document."; return; }
  document.title = url.split("/").pop() || "PDF";
  const reply = await window.aries.invoke("pdf_fetch", { url });
  const bytes = Uint8Array.from(atob(reply.base64), (c) => c.charCodeAt(0));
  doc = await pdfjs.getDocument({ data: bytes }).promise;
  document.getElementById("count").textContent = doc.numPages + " pages";
  msg.remove();
  await render();
}

document.getElementById("in").onclick = () => { scale = Math.min(4, scale * 1.2); if (doc) render(); };
document.getElementById("out").onclick = () => { scale = Math.max(0.4, scale / 1.2); if (doc) render(); };
start().catch((error) => { msg.textContent = "Could not open this PDF: " + error; });
