import { useState } from 'react';
import { ApiError, api, type ReproRun, type ReproRuns, type ReproTests } from '../api';
import { useAuth } from '../auth';
import { useQuery } from '../lib/useQuery';
import { Badge, Disclosure, Mono, Time } from './ui';

/** Only `reproduced` is ever shown as a reproduction (docs/adr/0040). */
const STATUS: Record<string, { label: string; tone: 'bad' | 'good' | 'warn' | 'info' | 'neutral' }> = {
  reproduced: { label: 'Reproduced', tone: 'bad' },
  failed_differently: { label: 'Not reproduced — failed differently', tone: 'warn' },
  passed: { label: 'Not reproduced — passed', tone: 'neutral' },
  blocked: { label: 'Not reproduced — blocked', tone: 'warn' },
  not_run: { label: 'Not run', tone: 'neutral' },
};

function download(name: string, text: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: name.endsWith('.json') || name.endsWith('.example') ? 'application/json' : 'text/javascript' }));
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function RunLine({ run }: { run: ReproRun }) {
  const s = STATUS[run.status ?? 'not_run'] ?? STATUS.not_run!;
  return (
    <li>
      <div className="tags">
        {run.state === 'queued' ? <Badge tone="info">Queued for a runner</Badge> : <Badge tone={s.tone}>{s.label}</Badge>}
        {run.purpose === 'verify_fix' && <Badge tone="info">fix check</Badge>}
        {run.base_url && <Mono>{run.base_url}</Mono>}
      </div>
      {run.evidence?.verdict?.why && <p className="dim break" style={{ fontSize: 13 }}>{run.evidence.verdict.why}</p>}
      {run.outcome?.blocked?.detail && <p className="cell-sub break">Step {run.outcome.blocked.step ?? '?'}: {run.outcome.blocked.detail}</p>}
      <div className="cell-sub">{run.reported_by ? `reported by ${run.reported_by}` : `asked by ${run.requested_by ?? '?'}`} · <Time iso={run.finished_at ?? run.created_at} /></div>
    </li>
  );
}

function RunAgain({ project, issueId, origins, onDone }: { project: string; issueId: string; origins: string[]; onDone: () => void }) {
  const [origin, setOrigin] = useState(origins[0] ?? '');
  const [state, setState] = useState<'idle' | 'busy' | 'done' | string>('idle');
  if (origins.length === 0) {
    return <p className="cell-sub">Run again: no runner origin is allowed for this project. A project admin lists the origins a run may name in the reproduction settings (<Mono>runner.allowed_base_urls</Mono>); a runner (<Mono>argus repro run --queued</Mono>) then picks the request up. Argus itself never connects to them.</p>;
  }
  const submit = async () => {
    setState('busy');
    try {
      await api.requestReproRun(project, issueId, origin);
      setState('done');
      onDone();
    } catch (e) {
      setState(e instanceof ApiError ? e.message : 'the request failed');
    }
  };
  return (
    <div className="actions">
      <label className="cell-sub">
        Run again against{' '}
        <select value={origin} onChange={(e) => setOrigin(e.target.value)}>
          {origins.map((o) => <option key={o} value={o}>{o}</option>)}
        </select>
      </label>
      <button className="btn btn-quiet" type="button" disabled={state === 'busy'} onClick={() => void submit()}>Queue the run</button>
      {state === 'done' && <span className="cell-sub">Queued: a runner with a fix key picks it up (<Mono>argus repro run --queued</Mono>).</span>}
      {state !== 'idle' && state !== 'busy' && state !== 'done' && <span className="cell-sub">{state}</span>}
    </div>
  );
}

function Missing({ tests }: { tests: ReproTests }) {
  const m = tests.manifest;
  const rows: string[] = [];
  for (const f of m.fixtures_needed ?? []) rows.push(`${f.what}: ${f.supply}`);
  for (const v of m.values_withheld ?? []) rows.push(`step ${v.step}: a ${v.kind ?? 'text'} value (${v.length ?? '?'}) is never recorded; a placeholder is typed unless ${v.supply} gives one`);
  for (const s of m.faults_staged ?? []) rows.push(`step ${s.step}: ${s.request} is made to fail as in production (network error)`);
  if (rows.length === 0) return <p className="cell-sub">Nothing to supply: the recorded steps, targets and failure are all the test needs.</p>;
  return (
    <ul className="stack-gap" style={{ gap: 4, fontSize: 13 }}>
      {rows.map((r) => <li key={r} className="break">{r}</li>)}
    </ul>
  );
}

/** The reproduction block of the hand-over panel: status with its proof, the generated tests, what is missing, run again. */
export function Reproduction({ project, issueId }: { project: string; issueId: string }) {
  const { canWrite } = useAuth();
  const runs = useQuery((s) => api.reproRuns(project, issueId, { signal: s }), [project, issueId]);
  const tests = useQuery((s) => api.reproTests(project, issueId, { signal: s }), [project, issueId]);
  const data: ReproRuns | undefined = runs.data?.data;
  const status = data?.reproduction?.status ?? 'not_run';
  const s = STATUS[status] ?? STATUS.not_run!;
  const t = tests.data?.data;
  const generated = t?.manifest?.status === 'generated';
  return (
    <div className="gap-box stack-gap" style={{ gap: 8 }}>
      <div className="tags"><b>Reproduction</b><Badge tone={s.tone}>{s.label}</Badge></div>
      <p className="dim" style={{ fontSize: 13 }}>{data?.reproduction?.statement ?? 'Loading the reproduction status…'}</p>
      {status === 'reproduced' && data?.reproduction?.why && <p className="cell-sub break">Proof: {data.reproduction.why} {data.reproduction.base_url && <>Against <Mono>{data.reproduction.base_url}</Mono>.</>}</p>}
      {data?.reproduction?.last_reproduced && status !== 'reproduced' && <p className="cell-sub">An earlier run reproduced it (<Time iso={data.reproduction.last_reproduced.at} />); the newest one did not.</p>}
      {data?.fix_check && <p className="cell-sub">Fix check (an extra signal; production traffic decides): {data.fix_check.status === 'passes_on_fixed_build' ? 'the test passes on the fixed build' : data.fix_check.status === 'still_reproduces' ? 'the failure still reproduces on the fixed build' : 'inconclusive'}.</p>}
      {tests.error ? <p className="cell-sub">The generated tests could not be loaded.</p> : !t ? null : generated ? (
        <>
          <div className="actions">
            {t.files.filter((f) => f.role !== 'manifest').map((f) => (
              <button key={f.path} type="button" className="btn btn-quiet" onClick={() => download(f.path, f.text)}>{f.path}</button>
            ))}
            {t.files.filter((f) => f.role === 'manifest').map((f) => (
              <button key={f.path} type="button" className="btn btn-quiet" onClick={() => download(f.path, f.text)}>manifest</button>
            ))}
          </div>
          <p className="cell-sub">{t.manifest.interactions_recorded ?? 0} recorded interaction(s). Run it with <Mono>argus repro run {issueId.slice(0, 8)}… --base-url &lt;build&gt;</Mono>: only a run whose failure has this issue's fingerprint counts as reproduced.</p>
          <Disclosure title="What the test needs from you">
            <Missing tests={t} />
          </Disclosure>
        </>
      ) : <p className="cell-sub">No test was generated: {t.manifest.reason}</p>}
      {data && data.runs.length > 0 && (
        <Disclosure title={`Runs (${data.runs.length})`}>
          <ul className="attempts">{data.runs.slice(0, 10).map((r) => <RunLine key={r.id} run={r} />)}</ul>
        </Disclosure>
      )}
      {canWrite && data && <RunAgain project={project} issueId={issueId} origins={data.runner?.allowed_base_urls ?? []} onDone={() => runs.reload()} />}
    </div>
  );
}
