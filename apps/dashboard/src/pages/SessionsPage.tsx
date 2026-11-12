import { useState, type FormEvent } from 'react';
import { Link, useSearchParams } from 'react-router';
import { ApiError, api } from '../api';
import { useProject } from '../components/Shell';
import { Badge, Empty, ErrorPanel, Loading, Mono, Notices, PlatformTag, Time } from '../components/ui';
import { fmtDuration, fmtInt, shortId } from '../lib/format';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

function DeleteSubject({ project, subjectId }: { project: string; subjectId: string }) {
  const [open, setOpen] = useState(false);
  const [confirm, setConfirm] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string; warnings: string[] } | null>(null);

  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    try {
      const env = await api.deleteSubject(project, subjectId);
      setResult({ ok: true, text: `Deletion requested (request ${env.data.request_id}, ${env.data.state}).`, warnings: env.warnings });
      setOpen(false);
    } catch (err) {
      setResult({ ok: false, text: `Deletion was not requested: ${err instanceof ApiError ? err.message : 'unexpected error'}.`, warnings: [] });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="danger-zone">
      <div className="actions" style={{ justifyContent: 'space-between' }}>
        <span>Delete all data stored for subject <Mono>{subjectId}</Mono></span>
        {!open && <button type="button" className="btn btn-danger" onClick={() => { setOpen(true); setResult(null); setConfirm(''); }}>Delete subject data…</button>}
      </div>
      {open && (
        <form className="inline-form" onSubmit={submit}>
          <label className="field">
            <span>Type the subject id to confirm. New events for it are rejected from now on; this cannot be undone.</span>
            <input className="input mono" value={confirm} onChange={(e) => setConfirm(e.target.value)} autoComplete="off" />
          </label>
          <button type="submit" className="btn btn-danger" disabled={busy || confirm !== subjectId}>{busy ? 'Requesting…' : 'Delete subject data'}</button>
          <button type="button" className="btn" onClick={() => setOpen(false)}>Cancel</button>
        </form>
      )}
      {result && <p className={result.ok ? 'toast' : 'form-error'} role="status">{result.text}</p>}
      {result && result.warnings.length > 0 && <Notices warnings={result.warnings} title="About this deletion" />}
    </div>
  );
}

export function SessionsPage() {
  const project = useProject();
  const [params, setParams] = useSearchParams();
  const subject = params.get('subject_id') ?? '';
  const errors = params.get('errors') === '1';
  const [draft, setDraft] = useState(subject);
  const q = useQuery((signal) => api.listSessions(project, { subject_id: subject || undefined, errors, limit: 100 }, { signal }), [project, subject, errors]);

  const update = (next: { subject_id?: string; errors?: boolean }) => {
    const merged = new URLSearchParams(params);
    if (next.subject_id !== undefined) { if (next.subject_id) merged.set('subject_id', next.subject_id); else merged.delete('subject_id'); }
    if (next.errors !== undefined) { if (next.errors) merged.set('errors', '1'); else merged.delete('errors'); }
    setParams(merged, { replace: true });
  };

  const sessions = q.data?.data ?? [];
  return (
    <>
      <header className="page-head"><h1>Sessions</h1></header>
      <section className="panel" aria-label="Session list">
        <div className="toolbar" style={{ padding: '12px 14px' }}>
          <form className="inline-form grow" onSubmit={(e) => { e.preventDefault(); update({ subject_id: draft.trim() }); }}>
            <label className="field" style={{ flex: '1 1 220px' }}>
              <span>Look up by subject id <span className="muted">(an unverified client claim, not proof of who the user was)</span></span>
              <input className="input mono" value={draft} onChange={(e) => setDraft(e.target.value)} placeholder="usr_8f41c2" maxLength={128} />
            </label>
            <button type="submit" className="btn">Look up</button>
            {subject && <button type="button" className="btn btn-quiet" onClick={() => { setDraft(''); update({ subject_id: '' }); }}>Clear</button>}
          </form>
          <label className="check">
            <input type="checkbox" checked={errors} onChange={(e) => update({ errors: e.target.checked })} /> With errors only
          </label>
        </div>

        {q.error ? <div style={{ padding: 14 }}><ErrorPanel error={q.error} what="session list" onRetry={q.reload} /></div>
          : !q.data ? <Loading rows={6} label="Loading sessions" />
          : sessions.length === 0 ? (
            <Empty title={subject || errors ? 'No sessions match' : 'No sessions yet'}>
              {subject ? 'No session carries this subject id. Ids are whatever the application passed to the SDK; check the exact value.' : errors ? 'No recent session has errors.' : 'Sessions appear when an SDK delivers events for this project.'}
            </Empty>
          ) : (
            <div className="table-wrap" style={{ borderTop: '1px solid var(--line)' }}>
              <table className="data">
                <thead>
                  <tr><th>Session</th><th>Last seen</th><th>Length</th><th>Release</th><th>Subject (claimed)</th><th className="num">Events</th><th className="num">Errors</th><th>Coverage</th></tr>
                </thead>
                <tbody>
                  {sessions.map((s) => {
                    const gap = s.max_sequence !== null ? Math.max(0, s.max_sequence + 1 - s.event_count) : 0;
                    const missing = Math.max(s.sdk_dropped, gap);
                    return (
                      <tr key={s.session_id}>
                        <td>
                          <Link to={paths.session(project, s.session_id)} className="mono" title={s.session_id}>{s.session_id.slice(0, 8)}…{shortId(s.session_id, 6)}</Link>
                          <div style={{ marginTop: 2 }}><PlatformTag platform={s.platform} /></div>
                        </td>
                        <td><Time iso={s.last_seen_at} /></td>
                        <td className="nowrap">{fmtDuration(Date.parse(s.last_seen_at) - Date.parse(s.started_at))}</td>
                        <td className="mono">{s.release ?? <span className="muted">none</span>}</td>
                        <td className="mono">{s.subject_id ?? <span className="muted">none</span>}</td>
                        <td className="num">{fmtInt(s.event_count)}</td>
                        <td className="num">
                          {s.error_count > 0 ? <b>{fmtInt(s.error_count)}</b> : '0'}
                          {s.crashed && <div><Badge tone="bad">Crashed</Badge></div>}
                        </td>
                        <td>
                          {missing > 0
                            ? <Badge tone="hatched" title={`SDK reported ${s.sdk_dropped} dropped; sequence numbers imply ${gap} never arrived`}>{fmtInt(missing)} missing</Badge>
                            : <Badge tone="good">No drops reported</Badge>}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
      </section>
      {q.data && <Notices warnings={q.data.warnings} truncated={q.data.truncated || sessions.length >= 100} truncatedText="Showing the 100 most recently active sessions. Older sessions are not listed; narrow by subject id or errors." title="About this list" />}
      {subject && q.data && <DeleteSubject key={subject} project={project} subjectId={subject} />}
    </>
  );
}
