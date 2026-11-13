// Wire probe for @getargus/react-native, run under Node (no React Native runtime: platform, app and
// the in-memory queue are passed in). Same events as node-probe.mjs.
import { startCapture } from './capture.mjs';

const mod = await import(process.argv[2] ?? '@getargus/react-native');
const capture = await startCapture();
mod.init({
  dsn: `http://probe-key@127.0.0.1:${capture.port}`,
  release: 'probe@1.0.0+1',
  environment: 'probe',
  platform: 'ios',
  app: { version: '1.0.0', build: '1' },
  persist: false,
  sessions: false,
});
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
