// The CommonJS twin of node-probe.mjs: the SDK is loaded with require() (the `require` export condition).
'use strict';
const target = process.argv[2] || '@getargus/node';
const mod = require(target);
(async () => {
  const { startCapture } = await import('./capture.mjs');
  const capture = await startCapture();
  mod.init({ dsn: `http://probe-key@127.0.0.1:${capture.port}`, release: 'probe@1.0.0', environment: 'probe', sessions: false });
  try {
    JSON.parse('{not json');
  } catch (e) {
    mod.captureException(e);
  }
  mod.captureMessage('probe.message', { level: 'warning' });
  await mod.flush(5000);
  await capture.close();
  process.stdout.write(`${JSON.stringify({ sdkVersion: mod.SDK_VERSION, batches: capture.batches })}\n`);
  process.exit(0);
})();
