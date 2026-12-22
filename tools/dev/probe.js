// Aries engine feature probe. Run with:
//   ARIES_DEV_EVAL="$(cat tools/dev/probe.js)" scripts/dev.sh 'data:text/html,<h1>probe</h1>'
// The result is written to ~/.cache/aries/logs/session-*.log as "dev eval".
(async () => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const r = {};
  const t = async (name, fn) => {
    try { r[name] = await Promise.race([fn(), sleep(3000).then(() => "timeout")]); }
    catch (e) { r[name] = "error: " + e; }
  };
  document.body.style.margin = "0";
  const tall = document.createElement("div");
  tall.style.height = "5000px";
  document.body.appendChild(tall);
  const css = document.createElement("style");
  css.textContent = `
    @keyframes slide { from { transform: translateX(0px); opacity: 0 } to { transform: translateX(100px); opacity: 1 } }
    #a { width: 50px; height: 50px; background: red; animation: slide 600ms linear 100ms 2 alternate; }
    #b { width: 50px; height: 50px; background: blue; transition: opacity 300ms linear; opacity: 1; }
  `;
  document.head.appendChild(css);

  await t("P1 rAF", async () => {
    const times = [];
    await new Promise((done) => {
      const step = (ts) => { times.push(ts); if (times.length < 30) requestAnimationFrame(step); else done(); };
      requestAnimationFrame(step);
    });
    const span = times[times.length - 1] - times[0];
    return { fps: Math.round((times.length - 1) / (span / 1000)), monotonic: times.every((v, i) => i === 0 || v > times[i - 1]) };
  });

  await t("P2 keyframes", async () => {
    const a = document.createElement("div"); a.id = "a";
    const ev = [];
    ["animationstart", "animationiteration", "animationend"].forEach((n) => a.addEventListener(n, (e) => ev.push(n + ":" + e.animationName)));
    document.body.prepend(a);
    const s0 = getComputedStyle(a).transform;
    await sleep(400);
    const s1 = getComputedStyle(a).transform, o1 = getComputedStyle(a).opacity;
    await sleep(1300);
    return { start: s0, mid: s1, midOpacity: o1, moved: s0 !== s1, events: ev };
  });

  await t("P2 transition", async () => {
    const b = document.createElement("div"); b.id = "b";
    document.body.prepend(b);
    getComputedStyle(b).opacity;
    await sleep(50);
    const ev = [];
    ["transitionrun", "transitionstart", "transitionend"].forEach((n) => b.addEventListener(n, () => ev.push(n)));
    b.style.opacity = "0";
    await sleep(150);
    const mid = getComputedStyle(b).opacity;
    await sleep(400);
    return { midOpacity: mid, interpolated: mid !== "0" && mid !== "1", events: ev };
  });

  await t("P3 WAAPI", async () => {
    const c = document.createElement("div");
    document.body.prepend(c);
    if (!c.animate) return "missing";
    const anim = c.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 400 });
    await sleep(200);
    return { midOpacity: getComputedStyle(c).opacity };
  });

  await t("P3 SMIL", async () => {
    const d = document.createElement("div");
    d.innerHTML = '<svg width="100" height="20"><rect id="r" width="10" height="10"><animate attributeName="width" from="10" to="90" dur="0.5s" fill="freeze"/></rect></svg>';
    document.body.prepend(d);
    await sleep(700);
    const rect = d.querySelector("#r");
    return { animVal: rect.width && rect.width.animVal ? rect.width.animVal.value : null };
  });

  await t("P4 smoothScroll", async () => {
    window.scrollTo(0, 0); await sleep(50);
    window.scrollTo({ top: 2000, behavior: "smooth" });
    await sleep(80);
    const mid = window.scrollY;
    await sleep(1200);
    return { mid, end: window.scrollY, smooth: mid > 0 && mid < 2000 };
  });

  await t("P5 WebGL", async () => {
    const c = document.createElement("canvas");
    const gl = c.getContext("webgl");
    if (!gl) return { webgl: false };
    gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT);
    const px = new Uint8Array(4); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
    return { clearWorks: px[0] === 255, webgl2: !!c.getContext("webgl2") };
  });

  await t("P5 WebGPU", async () => ({ navigatorGpu: !!navigator.gpu }));

  return JSON.stringify(r);
})()
