const which = process.argv[2];
const exports = process.argv.slice(3);
for (const name of exports) {
  const m = await import(`./out_${which}/hub_${which}.js?${name}`);
  const t = performance.now();
  try {
    const r = await Promise.race([m[name](), new Promise((_, rej) => setTimeout(() => rej(new Error('timed out after 5s')), 5000))]);
    console.log(`${which} ${name}: OK in ${(performance.now() - t).toFixed(0)}ms: ${r}`);
  } catch (e) {
    console.log(`${which} ${name}: ERROR: ${String(e && e.message || e).split('\n')[0]}`);
  }
}
process.exit(0);
