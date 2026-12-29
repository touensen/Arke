// One thread of Arke's: loads the same program over the same memory, then takes one job.
import init, { arke_worker } from './arke_web.js';

onmessage = async ({ data }) => {
  await init({ module_or_path: data.module, memory: data.memory, thread_stack_size: 2 << 20 });
  postMessage('ready');
  try {
    arke_worker();
  } catch (error) {
    postMessage(`failed: ${error?.stack ?? error}`);
  }
  close();
};
