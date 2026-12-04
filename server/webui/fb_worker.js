// Un hilo de la versión web con hilos (filebrowser_mt): comparte la memoria del programa y ejecuta
// las tareas que le manda `vfs::thread` (un puntero a la tarea en esa memoria). Los crea siempre la
// página, y al acabar cada tarea vuelven a su reserva.
import init, { fb_thread_run } from "./filebrowser_mt.js";

let ready = null;
self.onmessage = (e) => {
  const d = e.data;
  if (ready === null) {
    // primer mensaje: el módulo ya compilado, la memoria compartida y la pila de este hilo
    ready = init({ module_or_path: d.module, memory: d.memory, thread_stack_size: d.stack });
    return;
  }
  ready.then(() => {
    fb_thread_run(d);
    // libre otra vez: vuelve a la reserva de la página
    self.postMessage(0);
  });
};
