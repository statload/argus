// Behaviour probe: the Node SDK, loaded from argv[2] (a package name or a path to its dist), captures
// one handled error, one message and one operation and delivers them to a local endpoint. Prints
// the received batches as JSON (one line). Run the same probe against the monorepo build and the
// installed package: the shapes must be equal.
import { startCapture } from './capture.mjs';

const target = process.argv[2] ?? '@getargus/node';
const mod = await import(target);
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
