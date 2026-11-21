const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export async function get(url) {
  await sleep(150);
  return `lunch=tacos (from ${url})`;
}
export async function body() {
  await sleep(50);
  const bytes = new TextEncoder().encode('{"lunch": "tacos", "bus": "late", "temp": 4} -- a body longer than one 64-byte read');
  return (async function* () { for (const b of bytes) yield b; })();
}
