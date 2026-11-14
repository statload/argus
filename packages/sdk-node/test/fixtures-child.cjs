// Child process used by process.test.ts. Runs the BUILT package (dist) like an application would.
'use strict';
const off = process.env.ARGUS_OFF === '1';
const sdk = off ? null : require(process.env.ARGUS_DIST);
const scenario = process.env.SCENARIO;

if (scenario === 'own-handler') {
  // Application-installed handler: the process survives by the app's own choice.
  process.on('uncaughtException', () => process.stdout.write('APP_HANDLER\n'));
}
if (scenario === 'own-rejection-listener') {
  process.on('unhandledRejection', () => process.stdout.write('APP_REJECTION_LISTENER\n'));
}

if (sdk) {
  const options = { dsn: process.env.DSN || 'http://pk_test@127.0.0.1:9', healthIntervalMs: 0, release: 'worker@1.0.0' };
  if (process.env.EMERGENCY_DIR === 'false') options.emergencyDir = false;
  else if (process.env.EMERGENCY_DIR) options.emergencyDir = process.env.EMERGENCY_DIR;
  if (process.env.SPOOL_DIR) options.spoolDir = process.env.SPOOL_DIR;
  if (process.env.REJECTIONS) options.unhandledRejections = process.env.REJECTIONS;
  if (process.env.REQUEST_TIMEOUT_MS) options.delivery = { requestTimeoutMs: Number(process.env.REQUEST_TIMEOUT_MS) };
  if (process.env.CAPTURE === '1') {
    options.transport = {
      async send(req) {
        process.stdout.write('BATCH ' + JSON.stringify(req.batch) + '\n');
        return { type: 'response', status: 200, response: { schema_version: 1, batch_id: req.batch.batch_id, results: req.batch.events.map((e) => ({ event_id: e.event_id, status: 'accepted' })) } };
      },
    };
  }
  sdk.init(options);
  process.stdout.write('LISTENERS ' + JSON.stringify({ uncaughtException: process.listenerCount('uncaughtException'), unhandledRejection: process.listenerCount('unhandledRejection') }) + '\n');
}

const finish = async (code) => {
  if (sdk) {
    await sdk.flush(2000);
    const health = await sdk.getHealth();
    process.stdout.write('HEALTH ' + JSON.stringify(health) + '\n');
  }
  process.stdout.write('ALIVE\n');
  if (code !== undefined) process.exitCode = code;
};

switch (scenario) {
  case 'uncaught':
    setTimeout(() => {
      if (sdk) sdk.runWithContext({ request_id: 'req-crash', subject_id: 'user-9' }, () => { throw new TypeError('boom for ayse@example.com'); });
      else throw new TypeError('boom for ayse@example.com');
    }, 10);
    setTimeout(() => process.stdout.write('SHOULD_NOT_RUN\n'), 300);
    break;
  case 'rejection':
  case 'own-rejection-listener':
    setTimeout(() => { Promise.reject(new RangeError('rejected for veli@example.com')); }, 10);
    setTimeout(() => finish(), 150);
    break;
  case 'rejection-non-error':
    setTimeout(() => { Promise.reject('just a string'); }, 10);
    setTimeout(() => finish(), 150);
    break;
  case 'rejection-late-handled': {
    // Each step is scheduled by the one before it. Independent timers (reject at 10 ms, finish at
    // 200 ms) only looked ordered: when the process is starved of CPU past the later deadline,
    // both are due in the same loop turn and `finish` flushes before the handler is attached.
    setTimeout(() => {
      const p = Promise.reject(new Error('late'));
      // A new timer cannot fire before Node has reported the rejection as unhandled.
      setTimeout(() => {
        p.catch(() => {});
        // `rejectionHandled` is emitted on the tick after the handler is attached.
        setTimeout(() => finish(), 30);
      }, 30);
    }, 10);
    break;
  }
  case 'own-handler':
    setTimeout(() => { throw new Error('handled by app'); }, 10);
    setTimeout(() => finish(), 150);
    break;
  case 'exit-code':
    process.exitCode = 7;
    setTimeout(() => { throw new Error('boom with exit code'); }, 10);
    break;
  case 'idle':
    setTimeout(() => finish(0), 200);
    break;
  case 'flush-bounded': {
    // A serverless invocation: capture, then a bounded flush at the end of the handler.
    sdk.captureException(new Error('invocation failed'));
    const t0 = Date.now();
    sdk.flush(Number(process.env.FLUSH_MS)).then(async (ok) => {
      const health = await sdk.getHealth();
      process.stdout.write('FLUSH ' + JSON.stringify({ ok, ms: Date.now() - t0, queued: health.queue_depth, capabilities: health.capabilities }) + '\n');
      process.stdout.write('RETURNED_AT ' + Date.now() + '\n');
    });
    break;
  }
  case 'await-signal':
    // Waits to be signalled. APP_SIGNAL_HANDLER=1: the application's own graceful handler.
    if (process.env.APP_SIGNAL_HANDLER === '1') {
      for (const sig of ['SIGTERM', 'SIGINT', 'SIGHUP']) {
        process.on(sig, () => {
          process.stdout.write(`APP_GOT ${sig}\n`);
          process.exitCode = 3;
          clearInterval(keepAlive);
        });
      }
    }
    process.stdout.write('SIGNALS ' + JSON.stringify(['SIGTERM', 'SIGINT', 'SIGHUP', 'beforeExit', 'exit'].map((s) => process.listenerCount(s))) + '\n');
    process.stdout.write('READY\n');
    var keepAlive = setInterval(() => {}, 1000);
    break;
  default:
    throw new Error('unknown scenario ' + scenario);
}
