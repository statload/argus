import React, { useEffect, useState } from 'react';
import { Button, Platform, Pressable, SafeAreaView, ScrollView, StyleSheet, Text, TextInput, View } from 'react-native';
import {
  ArgusErrorBoundary,
  ArgusIgnore,
  ArgusTouchBoundary,
  breadcrumb,
  describeTouch,
  getClient,
  getRecorder,
  captureException,
  flush,
  getDiagnostics,
  getHealth,
  identify,
  mark,
  ready,
  reset,
  setConsent,
  setFlags,
  startOperation,
  track,
} from '@getargus/react-native';
import { getAppStartTiming } from '@getargus/expo';
import { NavigationContainer } from '@react-navigation/native';
import { launchConfig } from './src/argus';
import { CrashLab } from './src/crash-lab';
import { FULLSTACK_BUTTONS, runFullstack } from './src/fullstack';
import { Stack, navigationRef, navigationTracker } from './src/navigation';

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Keeps the JS thread busy: timers, touches handled in JS and renders all wait. */
function blockJs(ms: number) {
  const until = Date.now() + ms;
  while (Date.now() < until);
}

function Bomb({ armed }: { armed: boolean }) {
  if (armed) throw new Error('Argus example: render error');
  return null;
}

/**
 * What one synchronous call into the native module costs on this device: the SDK makes one per
 * screen view and per navigation start. `getAppStartTiming` is safe to repeat (the cold start was
 * consumed long before) and does the same work as the other performance calls: a lock and a few
 * clock reads.
 */
function measureNativeCallCost() {
  const calls = 1000;
  const t0 = performance.now();
  for (let i = 0; i < calls; i++) getAppStartTiming();
  track('example.native_call_cost', { calls, us_per_call: Math.round(((performance.now() - t0) / calls) * 1000) });
}

let scenarioRan = false;

function Home() {
  const [lines, setLines] = useState<string[]>([]);
  const [renderBomb, setRenderBomb] = useState(false);
  const log = (line: string) => setLines((prev) => [`${new Date().toISOString().slice(11, 19)}  ${line}`, ...prev].slice(0, 40));

  const showHealth = async () => {
    const h = await getHealth();
    if (!h) return log('Argus is not initialised');
    const c = h.capabilities;
    log(`queue=${h.queue_depth} delivered=${h.delivered} storage=${h.storage} last_failure=${h.last_failure ?? '-'}`);
    log(`native=${c.native_crash_capture} before_js=${c.native_installed_before_js} pending_reports=${c.native_pending_reports} rejections=${c.rejection_tracker} artifact_set=${c.artifact_set_source}`);
  };

  // The SDK's own diagnosis (G5): every problem with its fix. The JSON line (marker ARGUS_DIAGNOSTICS)
  // can be copied from the device log into `argus-build doctor --diagnostics <file>`.
  const showDiagnostics = async () => {
    const d = await getDiagnostics();
    console.log(`ARGUS_DIAGNOSTICS ${JSON.stringify(d)}`);
    if (d.problems.length === 0) return log('diagnostics: no problem found');
    for (const p of d.problems) log(`${p.severity} ${p.code}: ${p.fix}`);
  };

  useEffect(() => {
    // `ready()` resolves after the native startup sequence: crash reports of the previous run
    // have been drained and handed to the delivery queue by then.
    void ready().then(showHealth).then(runScenario);
    track('example.screen_shown', { screen: 'home' });
  }, []);

  // Automation: one row of the crash matrix, selected by the ARGUS_SCENARIO launch environment
  // variable (see README "Automated run"). Same code paths as the buttons below.
  const runScenario = async () => {
    const scenario = CrashLab?.scenario?.() ?? '';
    // Once per launch: the home screen mounts again when the user comes back to it.
    if (!scenario || scenarioRan) return;
    scenarioRan = true;
    log(`scenario: ${scenario}`);
    switch (scenario) {
      case 'js_fatal':
        setTimeout(() => {
          throw new Error('Argus example: fatal JS error');
        }, 0);
        return;
      case 'rejection':
        void Promise.reject(new Error('Argus example: unhandled rejection'));
        break;
      case 'render':
        setRenderBomb(true);
        break;
      case 'handled':
        try {
          JSON.parse('{not json');
        } catch (e) {
          captureException(e);
        }
        break;
      case 'native':
        (CrashLab?.crashNative ?? CrashLab?.crashJava)?.();
        return;
      case 'native_lib':
        CrashLab?.crashNativeLib?.();
        return;
      case 'native_pii':
        CrashLab?.crashWithPersonalData?.();
        return;
      case 'signal':
        CrashLab?.crashSignal?.();
        return;
      case 'prejs_arm':
        CrashLab?.armPreJsCrash();
        break;
      case 'op_native': {
        await identify('user-1');
        const op = startOperation('checkout.pay', { cart: 'C1' }, { critical: true });
        await op.persisted;
        (CrashLab?.crashNative ?? CrashLab?.crashJava)?.();
        return;
      }
      case 'recorder_native':
        // Flight recorder across a native crash. None of this is sent while the app runs: the
        // recorder holds it in memory and mirrors it to disk in batches (about once a second).
        // The launch after the crash sends it with the crash report — see scripts/mobile-recorder-crash.sh.
        setFlags({ checkout_v2: 'on', new_nav: true });
        mark('network.offline');
        breadcrumb('cart.opened', { items: 2 });
        for (let i = 0; i < 130; i++) breadcrumb('cart.scroll', { position: i });
        breadcrumb('cart.pay.tapped', { contact: 'buyer@example.com' });
        await sleep(2500); // more than one batch interval: the recorder is on disk
        (CrashLab?.crashNative ?? CrashLab?.crashJava)?.();
        return;
      case 'vitals':
        // Screen transition, then (on the detail screen) a main-thread hang and a JS stall.
        await sleep(1500);
        navigationRef.navigate('Detail', { id: '42' });
        return;
      case 'logout_identify':
        await reset();
        await identify('user-2');
        break;
      case 'logout_crash':
        // Crash right after logout: the report belongs to nobody — not to user-1 who just left,
        // and not to whoever logs in on the next launch (`identify_next`).
        await identify('user-1');
        await reset();
        (CrashLab?.crashNative ?? CrashLab?.crashJava)?.();
        return;
      case 'identify_next':
        await identify('user-3');
        break;
      case 'consent_withdraw_crash':
        // The user withdraws consent, then the app crashes. Even if the next launch has consent
        // again, this report must never be sent.
        await setConsent('withheld');
        (CrashLab?.crashNative ?? CrashLab?.crashJava)?.();
        return;
      case 'oom':
        CrashLab?.crashOom?.();
        return;
      case 'anr':
        // Main thread blocked far beyond the 5 s input-dispatch limit; the driver sends taps.
        CrashLab?.blockMainThread?.(30000);
        return;
      case 'exit_clean':
        await flush(5000);
        CrashLab?.exitClean?.();
        return;
      case 'native_then_corrupt':
        // The next launch overwrites the stored report before anything reads it, then this run dies.
        CrashLab?.armCorruptReports?.();
        (CrashLab?.crashNative ?? CrashLab?.crashJava)?.();
        return;
      case 'corrupt_queue': {
        // Overwrite the queue this SDK actually uses (health says which) and end the process.
        const storage = (await getHealth())?.storage;
        const target = storage === 'native_core' ? 'core' : storage === 'mmkv' ? 'mmkv' : 'sqlite';
        CrashLab?.corruptQueueAndExit?.(target);
        return;
      }
      case 'flood':
        // Queue under pressure (run it offline, with a small EXPO_PUBLIC_ARGUS_MAX_SPOOL_BYTES):
        // far more low-priority telemetry than the queue holds, and two errors in the middle of
        // it. Drop priority must cost the telemetry, oldest first, and keep the errors.
        for (let i = 0; i < 400; i++) {
          track('flood.tick', { i, pad: 'x'.repeat(600) }, i % 2 ? { level: 'debug' } : {});
          if (i === 50 || i === 200) captureException(new Error(`Argus example: error inside the flood #${i}`));
        }
        break;
      default:
        // `fs.<id>`: a scenario of the full-stack matrix (src/fullstack.ts, scripts/fullstack-matrix).
        if (scenario.startsWith('fs.')) await runFullstack(scenario.slice(3), launchConfig);
        break; // "idle": just start, drain reports and flush
    }
    await new Promise((r) => setTimeout(r, 1500));
    await flush(5000);
    showHealth();
    // Automation: what the SDK says about its queue, as an event the matrix can read on the server.
    const h = await getHealth();
    if (h) {
      track('example.health', { storage: h.storage, durable_spool: String(h.capabilities.durable_spool), dropped: JSON.stringify(h.dropped), queue_depth: h.queue_depth, core_moved: String(h.capabilities.native_core_moved_reports ?? '') });
      await flush(3000);
    }
  };

  const section = (title: string) => <Text style={styles.section}>{title}</Text>;

  return (
    <SafeAreaView style={styles.root}>
      <ScrollView contentContainerStyle={styles.content}>
        <Text style={styles.title}>Argus RN example</Text>

        {section('JavaScript')}
        <Button
          title="JS error (uncaught, in an event handler)"
          onPress={() => {
            const listing = {} as { price: { amount: number } };
            log(String(listing.price.amount)); // TypeError → ErrorUtils global handler
          }}
        />
        <Button
          title="JS fatal error (thrown from a timer)"
          onPress={() => {
            setTimeout(() => {
              throw new Error('Argus example: fatal JS error'); // release builds: the app is terminated
            }, 0);
          }}
        />
        <Button
          title="Unhandled promise rejection"
          onPress={() => {
            void Promise.reject(new Error('Argus example: unhandled rejection'));
            log('rejected a promise nobody handles');
          }}
        />
        <Button
          title="Rejection handled late"
          onPress={() => {
            const p = Promise.reject(new Error('Argus example: handled late'));
            setTimeout(() => p.catch(() => log('late handler attached')), 1500);
          }}
        />
        <ArgusErrorBoundary
          fallback={({ reset: retry, captureId }) => (
            <Button title={`Render error captured (${captureId?.slice(0, 8)}) — reset`} onPress={() => (setRenderBomb(false), retry())} />
          )}
        >
          <Bomb armed={renderBomb} />
          <Button title="Render error (error boundary)" onPress={() => setRenderBomb(true)} />
        </ArgusErrorBoundary>
        <Button
          title="Handled error"
          onPress={() => {
            try {
              JSON.parse('{not json');
            } catch (e) {
              log(`captured ${captureException(e)}`);
            }
          }}
        />

        <Button title="SDK diagnostics (what is wrong, and the fix)" onPress={() => void showDiagnostics()} />

        {section('Interactions (taps and text fields, value-free)')}
        <Button testID="open-offer" title="Open the offer form" onPress={() => navigationRef.navigate('Offer')} />

        {section('Performance')}
        <Button title="Open the detail screen" onPress={() => navigationRef.navigate('Detail', { id: '42' })} />
        <Button title="Block the main thread for 1 s" disabled={!CrashLab?.blockMainThread} onPress={() => CrashLab?.blockMainThread?.(1000)} />
        <Button title="Block the JS thread for 600 ms" onPress={() => blockJs(600)} />

        {section('Native (needs a dev or release build)')}
        {Platform.OS === 'ios' && <Button title="Native iOS crash" color="#b91c1c" disabled={!CrashLab?.crashNative} onPress={() => CrashLab?.crashNative?.()} />}
        {Platform.OS === 'android' && <Button title="Android Java crash" color="#b91c1c" disabled={!CrashLab?.crashJava} onPress={() => CrashLab?.crashJava?.()} />}
        <Button
          title="Arm pre-JS crash for the next launch"
          color="#b91c1c"
          disabled={!CrashLab}
          onPress={() => {
            CrashLab?.armPreJsCrash();
            log('armed: close the app and open it again; it will crash during startup, then open it once more');
          }}
        />

        {section('Context')}
        <Button
          title="Critical operation, then crash inside it"
          onPress={async () => {
            const op = startOperation('checkout.pay', { cart: 'C1' }, { critical: true });
            log(`operation ${op.operation_id} persisted natively: ${await op.persisted}`);
            log('now press a native crash button: the report will carry this operation_id');
          }}
        />
        <Button title="identify('user-1')" onPress={async () => log(`identify durable natively: ${await identify('user-1')}`)} />
        <Button title="reset() — logout" onPress={async () => (await reset(), log('logged out: identity epoch advanced'))} />
        <Button
          title="fetch"
          onPress={async () => {
            const res = await fetch(`${process.env.EXPO_PUBLIC_API_ORIGIN ?? 'https://example.com'}/listings/1234?token=never-recorded`).catch((e: Error) => e);
            log(res instanceof Error ? `fetch failed: ${res.message}` : `fetch → ${res.status}`);
          }}
        />
        <Button title="Flush + health" onPress={async () => (await flush(5000), showHealth())} />

        {section('Full stack (tRPC backend, Postgres, Redis, BullMQ)')}
        <Button title="Full-stack scenarios" onPress={() => navigationRef.navigate('FullStack')} />

        <View style={styles.log}>
          {lines.map((l, i) => (
            <Text key={i} style={styles.line}>
              {l}
            </Text>
          ))}
        </View>
      </ScrollView>
    </SafeAreaView>
  );
}

/** Second screen: something to navigate to, with enough rows that mounting it is real work. */
function Detail() {
  const rows = Array.from({ length: 400 }, (_, i) => i);
  useEffect(() => {
    if (CrashLab?.scenario?.() !== 'vitals') return;
    void (async () => {
      await sleep(1000);
      CrashLab?.blockMainThread?.(1000);
      await sleep(2500);
      blockJs(600);
      await sleep(1000);
      measureNativeCallCost();
      navigationRef.goBack();
      await sleep(1500);
      await flush(5000);
    })();
  }, []);
  return (
    <SafeAreaView style={styles.root}>
      <ScrollView contentContainerStyle={styles.content}>
        <Text style={styles.title}>Detail</Text>
        <Button title="Back" onPress={() => navigationRef.goBack()} />
        <Button title="Block the main thread for 1 s" disabled={!CrashLab?.blockMainThread} onPress={() => CrashLab?.blockMainThread?.(1000)} />
        <Button title="Block the JS thread for 600 ms" onPress={() => blockJs(600)} />
        {rows.map((i) => (
          <Text key={i} style={styles.line}>
            row {i}
          </Text>
        ))}
      </ScrollView>
    </SafeAreaView>
  );
}

/**
 * What the interaction capture records (README "User interactions"): taps by testID / label /
 * role, a field's kind and length class, never its value or the text of a row. "Send offer"
 * fails the way an app bug does: a TypeError thrown inside the press handler.
 */
function Offer() {
  const [email, setEmail] = useState('');
  const [amount, setAmount] = useState('');
  const [note, setNote] = useState('');
  const [cost, setCost] = useState('');

  // What describing one press costs on this device, from the press's own event (the walk from the
  // touched view to the boundary and the description), and what recording costs at the class's cap.
  const measure = (e: unknown) => {
    const rounds = 2000;
    const t0 = performance.now();
    let described: Record<string, unknown> | undefined;
    for (let i = 0; i < rounds; i++) described = describeTouch(e);
    const t1 = performance.now();
    const client = getClient();
    for (let i = 0; i < rounds; i++) client?.interaction('ui.click', { target: { tag: 'Pressable', role: 'button', name: 'Measure', test_id: 'measure-interactions' } });
    const t2 = performance.now();
    const held = getRecorder()?.classes.interaction;
    const line = `describe_us=${(((t1 - t0) / rounds) * 1000).toFixed(1)} record_us=${(((t2 - t1) / rounds) * 1000).toFixed(1)} held=${JSON.stringify(held ?? null)} target=${JSON.stringify(described ?? null)}`;
    console.log(`ARGUS_INTERACTION_COST ${line}`);
    setCost(line);
  };

  return (
    <SafeAreaView style={styles.root}>
      <ScrollView contentContainerStyle={styles.content} keyboardShouldPersistTaps="handled">
        <Text style={styles.title}>Offer</Text>
        <TextInput testID="offer-email" placeholder="E-mail" keyboardType="email-address" autoCapitalize="none" value={email} onChangeText={setEmail} style={styles.input} />
        <TextInput testID="offer-amount" placeholder="Amount" keyboardType="number-pad" value={amount} onChangeText={setAmount} style={styles.input} />
        <ArgusIgnore>
          <TextInput testID="offer-note" placeholder="Private note (ignored)" value={note} onChangeText={setNote} style={styles.input} />
        </ArgusIgnore>
        {/* A row showing someone's name: tapped, it is recorded by its kind only, never by its text. */}
        <Pressable onPress={() => setNote('')} style={styles.row}>
          <Text>Ayşe Yılmaz · Kadıköy</Text>
        </Pressable>
        <Pressable
          testID="offer-send"
          accessibilityRole="button"
          accessibilityLabel="Send offer"
          style={styles.primary}
          onPress={() => {
            const offer = {} as { listing: { price: number } };
            log(`sending ${email.length} ${offer.listing.price}`); // TypeError → ErrorUtils global handler
          }}
        >
          <Text style={styles.primaryText}>Send offer</Text>
        </Pressable>
        <Button title="Back" onPress={() => navigationRef.goBack()} />
        <Pressable testID="measure-interactions" accessibilityRole="button" accessibilityLabel="Measure" style={styles.row} onPress={(e) => measure(e)}>
          <Text>Measure interaction cost</Text>
        </Pressable>
        <Text style={styles.line}>{cost}</Text>
      </ScrollView>
    </SafeAreaView>
  );
}

const log = (line: string) => console.log(line);

/**
 * The full-stack matrix's scenarios as buttons: the same code the driver starts by intent
 * (`--es ARGUS_SCENARIO fs.<id>`). The backend origin comes from `api=` in the launch configuration
 * (scripts/fullstack-matrix/run.mjs passes it), else EXPO_PUBLIC_API_ORIGIN.
 */
function FullStack() {
  const [last, setLast] = useState('');
  const api = launchConfig.api ?? process.env.EXPO_PUBLIC_API_ORIGIN;
  return (
    <SafeAreaView style={styles.root}>
      <ScrollView contentContainerStyle={styles.content}>
        <Text style={styles.title}>Full stack</Text>
        <Text style={styles.line}>backend: {api ?? 'not configured (api= / EXPO_PUBLIC_API_ORIGIN)'}</Text>
        <Button title="Back" onPress={() => navigationRef.goBack()} />
        {FULLSTACK_BUTTONS.map((b, i) => (
          <Button
            key={i}
            title={b.title}
            disabled={!api}
            onPress={async () => {
              setLast(`running ${b.title}…`);
              await runFullstack(b.id, { ...launchConfig, ...(api ? { api } : {}), ...b.cfg });
              setLast(`done: ${b.title}`);
            }}
          />
        ))}
        <Text style={styles.line}>{last}</Text>
      </ScrollView>
    </SafeAreaView>
  );
}

export default function App() {
  // Taps and committed text fields of every screen go through this one View (README "User interactions").
  return (
    <ArgusTouchBoundary>
      <NavigationContainer ref={navigationRef} onReady={navigationTracker.onReady} onStateChange={navigationTracker.onStateChange}>
      <Stack.Navigator initialRouteName="Home">
        <Stack.Screen name="Home" component={Home} />
        <Stack.Screen name="Detail" component={Detail} />
        <Stack.Screen name="FullStack" component={FullStack} />
        <Stack.Screen name="Offer" component={Offer} />
      </Stack.Navigator>
    </NavigationContainer>
    </ArgusTouchBoundary>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
  content: { padding: 16, gap: 8 },
  title: { fontSize: 22, fontWeight: '600' },
  section: { marginTop: 12, fontSize: 13, fontWeight: '600', opacity: 0.6, textTransform: 'uppercase' },
  log: { marginTop: 16 },
  input: { borderWidth: 1, borderColor: '#999', borderRadius: 6, padding: 10 },
  row: { padding: 12, backgroundColor: '#eee', borderRadius: 6 },
  primary: { padding: 14, backgroundColor: '#1d4ed8', borderRadius: 6, alignItems: 'center' },
  primaryText: { color: 'white', fontWeight: '600' },
  line: { fontFamily: Platform.select({ ios: 'Menlo', default: 'monospace' }), fontSize: 11, marginBottom: 2 },
});
