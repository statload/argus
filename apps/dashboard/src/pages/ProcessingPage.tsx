import { useState } from 'react';
import { ApiError, api, type DeadJob, type JobMetricRow } from '../api';
import { useAuth } from '../auth';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, Loading, Notices, Panel, Time } from '../components/ui';
import { fmtDuration, fmtInt } from '../lib/format';
import { ALARM_LABEL, ALARM_TONE, laneLabel } from '../lib/plain';
import { useQuery } from '../lib/useQuery';

/** The server side of a 403 here: viewers and read keys do not see queue numbers. */
function NotForRole() {
  return (
    <div className="panel state-panel" role="alert">
      <h2>Only for project administrators</h2>
      <p>How the server processes this project's data is shown to members who can change the project. Your role can read issues and evidence, but not this page. Ask an owner of the project if you need it.</p>
    </div>
  );
}

function Alarms({ project }: { project: string }) {
  const q = useQuery((s) => api.projectAlarms(project, 15, { signal: s }), [project]);
  if (q.error) return q.error.status === 403 ? <NotForRole /> : <ErrorPanel error={q.error} what="alarms" onRetry={q.reload} />;
  if (!q.data) return <div className="panel"><Loading rows={5} label="Loading alarms" /></div>;
  const d = q.data.data;
  const open = d.alarms.filter((a) => a.level !== 'ok');
  const ok = d.alarms.filter((a) => a.level === 'ok');
  return (
    <>
      <Panel title="Alarms" hint={`last ${d.window_minutes} minutes, this project only`} actions={<button type="button" className="btn btn-quiet" onClick={q.reload}>Check again</button>} flush>
        <p className="status-line" style={{ padding: '0 14px 10px' }}>
          <Badge tone={ALARM_TONE[d.status] ?? 'neutral'}>{d.status === 'ok' ? 'Nothing wrong' : ALARM_LABEL[d.status] ?? d.status}</Badge>
          <span className="muted" style={{ fontSize: 12.5 }}>checked <Time iso={d.at} /></span>
        </p>
        <ul className="check-list" style={{ borderTop: '1px solid var(--line)' }}>
          {open.map((a) => (
            <li key={a.check}>
              <Badge tone={ALARM_TONE[a.level] ?? 'neutral'}>{ALARM_LABEL[a.level] ?? a.level}</Badge>
              <div className="stack-gap" style={{ gap: 3 }}><h3>{a.summary}</h3>{a.fix && <p className="fix">What to do: {a.fix}</p>}</div>
            </li>
          ))}
          {ok.length > 0 && (
            <li>
              <Badge tone="good">OK</Badge>
              <div><h3>{fmtInt(ok.length)} {ok.length === 1 ? 'check' : 'checks'} passed</h3><p>{ok.map((a) => a.summary).join(' · ')}</p></div>
            </li>
          )}
        </ul>
      </Panel>
      <Notices warnings={q.data.warnings} title="What this page does not cover" />
    </>
  );
}

function MetricsTable({ rows, by }: { rows: JobMetricRow[]; by: 'lane' | 'kind' }) {
  return (
    <div className="table-wrap">
      <table className="data">
        <thead><tr><th>{by === 'lane' ? 'Work' : 'Job'}</th><th className="num">Done</th><th className="num">Failed</th><th className="num">Gave up</th><th className="num">Waited (p95)</th><th className="num">Ran (p95)</th></tr></thead>
        <tbody>
          {rows.map((r) => (
            <tr key={r.lane + r.kind}>
              <td>{by === 'lane' ? laneLabel(r.lane) : <span className="mono">{r.kind}</span>}{by === 'kind' && <div className="cell-sub">{laneLabel(r.lane)}</div>}{(r.lease_expired + r.lease_lost) > 0 && <div className="cell-sub">{fmtInt(r.lease_expired + r.lease_lost)} interrupted (a worker stopped)</div>}</td>
              <td className="num">{fmtInt(r.completed)}</td>
              <td className="num">{r.failed > 0 ? <b>{fmtInt(r.failed)}</b> : '0'}{r.timed_out > 0 && <div className="cell-sub">{fmtInt(r.timed_out)} timed out</div>}</td>
              <td className="num">{fmtInt(r.dead)}</td>
              <td className="num">{fmtDuration(r.wait.p95_ms)}</td>
              <td className="num">{fmtDuration(r.run.p95_ms)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Metrics({ project }: { project: string }) {
  const [minutes, setMinutes] = useState(60);
  const [by, setBy] = useState<'lane' | 'kind'>('lane');
  const q = useQuery((s) => api.jobMetrics(project, minutes, { signal: s }), [project, minutes]);
  if (q.error) return q.error.status === 403 ? null : <ErrorPanel error={q.error} what="job metrics" onRetry={q.reload} />;
  const rows = by === 'lane' ? q.data?.data.lanes ?? [] : q.data?.data.kinds ?? [];
  return (
    <Panel
      title="Processing work"
      hint="what the server did with this project's data"
      actions={(
        <div className="actions">
          <div role="group" aria-label="Group by" className="actions">
            <button type="button" className="btn btn-quiet" aria-pressed={by === 'lane'} onClick={() => setBy('lane')}>By kind of work</button>
            <button type="button" className="btn btn-quiet" aria-pressed={by === 'kind'} onClick={() => setBy('kind')}>By job</button>
          </div>
          <label className="field" style={{ flexDirection: 'row', alignItems: 'center', gap: 6 }}><span>Window</span>
            <select value={minutes} onChange={(e) => setMinutes(Number(e.target.value))}>
              <option value={60}>1 hour</option><option value={1440}>24 hours</option><option value={10080}>7 days</option>
            </select>
          </label>
        </div>
      )}
      flush
    >
      {!q.data ? <Loading rows={4} label="Loading job metrics" /> : rows.length === 0 ? <Empty title="Nothing processed">No job of this project ran in this window.</Empty> : <MetricsTable rows={rows} by={by} />}
      <p className="footnote">Waited: from when a job was due to when a worker took it. Ran: how long it took. p95 means 95 of 100 jobs were at most this long.</p>
    </Panel>
  );
}

function DeadJobs({ project }: { project: string }) {
  const { canWrite } = useAuth();
  const q = useQuery((s) => api.deadJobs(project, { signal: s }), [project]);
  const [done, setDone] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  if (q.error) return q.error.status === 403 ? null : <ErrorPanel error={q.error} what="failed jobs" onRetry={q.reload} />;
  async function rerun(j: DeadJob) {
    setError(null);
    setDone(null);
    try {
      await api.rerunJob(project, j.id);
      setDone(`Job ${j.id} is queued again.`);
      q.reload();
    } catch (e) {
      setError(`Job ${j.id} was not queued: ${e instanceof ApiError ? e.message : 'unexpected error'}.`);
    }
  }
  const jobs = q.data?.data.jobs ?? [];
  return (
    <Panel title="Work that gave up" hint="jobs that failed every attempt, kept 30 days" flush>
      {!q.data ? <Loading rows={2} label="Loading failed jobs" /> : jobs.length === 0 ? <Empty title="Nothing gave up">Every job of this project finished or is still being retried.</Empty> : (
        <div className="table-wrap">
          <table className="data">
            <thead><tr><th>Job</th><th>Why it failed</th><th className="num">Attempts</th><th>Gave up</th><th /></tr></thead>
            <tbody>
              {jobs.map((j) => (
                <tr key={j.id}>
                  <td><span className="mono">{j.kind}</span><div className="cell-sub">#{j.id}</div></td>
                  <td className="break" style={{ minWidth: 220 }}>{j.last_error ?? <span className="muted">no reason recorded</span>}</td>
                  <td className="num">{fmtInt(j.attempts)}</td>
                  <td><Time iso={j.dead_at} /></td>
                  <td>{canWrite && <button type="button" className="btn" onClick={() => void rerun(j)}>Run again</button>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {(done || error) && <p className={done ? 'toast' : 'form-error'} role={done ? 'status' : 'alert'} style={{ margin: '0 14px 12px' }}>{done ?? error}</p>}
      <p className="footnote">Running a job again is safe: what it does is applied at most once. Alerts that could not be delivered are listed under each alert rule, not here.</p>
    </Panel>
  );
}

export function ProcessingPage() {
  const project = useProject();
  return (
    <>
      <header className="page-head">
        <div>
          <h1>Processing</h1>
          <p className="sub">Whether the server keeps up with this project: alarms, how long work waits, and work that gave up.</p>
        </div>
      </header>
      <Alarms project={project} />
      <Metrics project={project} />
      <DeadJobs project={project} />
    </>
  );
}
