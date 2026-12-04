// Arranque del cliente web: idioma de la página, pantalla de carga y errores visibles (sin WebGL o si
// falla la descarga del .wasm la página no se queda en negro).
const es = (navigator.language || "en").toLowerCase().startsWith("es");
document.documentElement.lang = es ? "es" : (navigator.language || "en");
const status = document.getElementById("fb_status");
const msg = document.getElementById("fb_msg");
const say = (text, err) => {
  msg.textContent = text;
  status.classList.toggle("err", !!err);
  status.style.display = "flex";
};
say(es ? "Cargando…" : "Loading…");
const fail = (e) => {
  console.error(e);
  say((es ? "No se pudo iniciar File Browser: " : "File Browser could not start: ") + (e && e.message ? e.message : e), true);
};
window.addEventListener("error", (ev) => fail(ev.error || ev.message));
window.addEventListener("unhandledrejection", (ev) => fail(ev.reason));
const canvas = document.getElementById("fb_canvas");
// la prueba se hace en un lienzo aparte: uno que ya tiene contexto no daría otro a eframe
const probe = document.createElement("canvas");
const gl = probe.getContext("webgl2") || probe.getContext("webgl");
if (!gl) {
  say(es ? "Este navegador no tiene WebGL (o está desactivado): File Browser lo necesita para dibujar." : "This browser has no WebGL (or it is disabled): File Browser needs it to draw.", true);
} else {
  // el contexto de prueba se suelta enseguida
  const lose = gl.getExtension("WEBGL_lose_context");
  if (lose) lose.loseContext();
  try {
    // El servidor dice si deja modificar archivos (--write)
    let writable = false;
    try {
      const r = await fetch("../api/info");
      if (r.ok) writable = !!(await r.json()).write;
    } catch (e) {}
    // Con hilos si la página está aislada (HTTPS o localhost, con las cabeceras COOP/COEP del
    // servidor) y el binario trae esa variante; si no, o si no llega a arrancar, la de siempre.
    // `?nothreads` en la dirección fuerza la de siempre.
    let app = null;
    if (self.crossOriginIsolated && !new URLSearchParams(location.search).has("nothreads")) {
      try {
        const mt = await import("./filebrowser_mt.js");
        await mt.default();
        app = mt;
      } catch (e) {
        console.warn("File Browser: sin hilos", e);
      }
    }
    if (!app) {
      app = await import("./filebrowser_web.js");
      await app.default();
    }
    await app.start(canvas, writable);
    status.style.display = "none";
  } catch (e) {
    fail(e);
  }
}
