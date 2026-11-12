import { useState } from 'react';
import { Link } from 'react-router';
import { api } from '../api';
import type { ArtifactRef, EventDetail, Json } from '../api/types';
import { absTime, fmtBytes, fmtDuration, relTime } from '../lib/format';
import { shortSha } from '../lib/frames';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';
import { StackTrace } from './StackTrace';
import { kindLabel } from './TimelineEventRow';
import { Badge, Disclosure, ErrorPanel, JsonTree, KV, LevelBadge, Loading, Mono, Notices, Panel, PlatformTag, ProvisionalBadge, SymbolicationBadge } from './ui';

function resolutionTone(resolution: string): 'good' | 'hatched' | 'warn' | 'bad' {
  if (resolution === 'resolved') return 'good';
  if (resolution === 'missing') return 'hatched';
  if (resolution === 'not_ready') return 'warn';
  return 'bad';
}
const RESOLUTION_LABEL: Record<string, string> = { resolved: 'Resolved', missing: 'Missing', not_ready: 'Not ready', invalid: 'Invalid' };

function ArtifactSetStatus({ project, setId }: { project: string; setId: string }) {
  const q = useQuery((signal) => api.getArtifactSet(project, setId, { signal }), [project, setId]);
  if (q.loading) return <Loading rows={2} label="Loading artifact set" />;
  if (q.error) return <p className="muted">Artifact set status could not be loaded ({q.error.code}).</p>;
  if (!q.data) return null;
  const set = q.data.data;
  const tone = set.status === 'ready' ? 'good' : set.status === 'pending' ? 'warn' : set.status === 'missing' ? 'hatched' : 'bad';
  const label = set.status === 'missing' ? 'Never registered' : set.status === 'ready' ? 'Ready' : set.status === 'pending' ? 'Pending upload' : set.status;
  return (
    <div className="stack-gap" style={{ gap: 10 }}>
      <KV
        rows={[
          ['Set status', <Badge tone={tone}>{label}</Badge>],
          set.git_sha ? ['Commit', <Mono>{set.git_sha}</Mono>] : null,
          set.release ? ['Release', <Mono>{set.release}</Mono>] : null,
          set.update_id ? ['OTA update', <Mono>{set.update_id}</Mono>] : null,
          set.parent_artifact_set_id ? ['Native build set', <Mono>{set.parent_artifact_set_id}</Mono>] : null,
          set.ready_at ? ['Ready', absTime(set.ready_at)] : set.created_at ? ['Registered', absTime(set.created_at)] : null,
        ]}
      />
      {set.files.length > 0 && (
        <div className="table-wrap">
          <table className="data">
            <thead><tr><th>File</th><th>Kind</th><th className="num">Size</th><th>State</th></tr></thead>
            <tbody>
              {set.files.map((f) => (
                <tr key={`${f.name}-${f.sha256 ?? ''}`}>
                  <td className="mono break">{f.name}</td>
                  <td>{f.kind}</td>
                  <td className="num">{fmtBytes(f.size)}</td>
                  <td>
                    <Badge tone={f.state === 'uploaded' ? 'good' : f.state === 'missing' ? 'hatched' : 'bad'}>{f.state === 'uploaded' ? 'Uploaded' : f.state === 'missing' ? 'Not uploaded' : f.state}</Badge>
                    {f.detail ? <div className="muted break" style={{ fontSize: 12.5 }}>{f.detail}</div> : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <Notices warnings={q.data.warnings} truncated={q.data.truncated} title="About this artifact set" />
    </div>
  );
}

function ArtifactsPanel({ project, event }: { project: string; event: EventDetail }) {
  const artifacts: ArtifactRef[] = event.derived?.artifacts ?? [];
  const [showSet, setShowSet] = useState(false);
  if (artifacts.length === 0 && !event.artifact_set_id) return null;
  return (
    <Panel title="Artifacts" hint="What was asked for to symbolicate this stack, and what was found">
      <div className="stack-gap" style={{ gap: 12 }}>
        {artifacts.length > 0 ? (
          <div className="table-wrap">
            <table className="data">
              <thead><tr><th>Kind</th><th>Requested</th><th>Resolution</th></tr></thead>
              <tbody>
                {artifacts.map((a, i) => (
                  <tr key={`${a.request}-${i}`}>
                    <td className="nowrap">{a.kind}</td>
                    <td>
                      <span className="mono break">{a.request}</span>
                      {a.detail ? <div className="muted break" style={{ fontSize: 12.5 }}>{a.detail}</div> : null}
                    </td>
                    <td className="nowrap">
                      <Badge tone={resolutionTone(a.resolution)}>{RESOLUTION_LABEL[a.resolution] ?? a.resolution}</Badge>
                      {a.sha256 ? <div className="mono muted" style={{ fontSize: 11.5 }} title={a.sha256}>sha256 {shortSha(a.sha256)}</div> : null}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="muted">No artifact lookups were recorded for this event.</p>
        )}
        {event.artifact_set_id ? (
          <div>
            <KV rows={[['Artifact set', <Mono>{event.artifact_set_id}</Mono>]]} />
            <button type="button" className="btn btn-quiet" aria-expanded={showSet} onClick={() => setShowSet((v) => !v)} style={{ marginLeft: -6, marginTop: 4 }}>
              <span className="caret" aria-hidden="true" /> {showSet ? 'Hide upload status' : 'Check upload status of this set'}
            </button>
            {showSet && <div style={{ marginTop: 8 }}><ArtifactSetStatus project={project} setId={event.artifact_set_id} /></div>}
          </div>
        ) : (
          <p className="dim">The event carries no artifact set id, so the exact build cannot be identified.</p>
        )}
      </div>
    </Panel>
  );
}

function CrashPanel({ event }: { event: EventDetail }) {
  const crash = event.derived?.crash;
  const ctx = event.raw?.crash_context;
  if (!crash && !ctx) return null;
  return (
    <Panel title="Crash" hint={crash ? (crash.classification === 'crash' ? 'Proven crash' : 'Exit observation, not provably a crash') : undefined}>
      <div className="grid-2">
        <div>
          {crash ? (
            <KV
              rows={[
                ['Classification', <Badge tone={crash.classification === 'crash' ? 'bad' : 'warn'}>{crash.classification === 'crash' ? 'Crash' : crash.classification === 'observation' ? 'Observation' : crash.classification}</Badge>],
                crash.signal ? ['Signal', <Mono>{crash.signal}</Mono>] : null,
                crash.code ? ['Code', <Mono>{crash.code}</Mono>] : null,
                crash.address ? ['Address', <Mono>{crash.address}</Mono>] : null,
                crash.thread ? ['Thread', <Mono>{crash.thread}</Mono>] : null,
                crash.exit_reason ? ['Exit reason', <Mono>{crash.exit_reason}</Mono>] : null,
              ]}
            />
          ) : (
            <p className="muted">The crash report has not been parsed yet.</p>
          )}
        </div>
        <div>
          {ctx ? (
            <KV
              rows={[
                ['Context', ctx.uncertain
                  ? <Badge tone="hatched" title="The operation active at crash time could not be proven.">Uncertain</Badge>
                  : <Badge tone="good">Persisted before the crash</Badge>],
                typeof ctx.context_revision === 'number' ? ['Revision', String(ctx.context_revision)] : null,
                ctx.context_persisted_at ? ['Persisted', <>{absTime(ctx.context_persisted_at)}{event.occurred_at ? <span className="muted"> ({fmtDuration(Math.abs(Date.parse(event.occurred_at) - Date.parse(ctx.context_persisted_at)))} before the crash)</span> : null}</>] : null,
                typeof ctx.identity_epoch === 'number' ? ['Identity epoch', String(ctx.identity_epoch)] : null,
                ctx.collector_report_id ? ['Collector report', <Mono>{ctx.collector_report_id}</Mono>] : null,
                ctx.installation_id ? ['Installation', <Mono>{ctx.installation_id}</Mono>] : null,
              ]}
            />
          ) : (
            <p className="muted">No crash context was persisted with this report.</p>
          )}
          {ctx?.uncertain && <p className="dim" style={{ fontSize: 13, marginTop: 8 }}>Session, operation and subject shown for this crash are the last values persisted before the process died. They may not be what was active at the moment of the crash.</p>}
        </div>
      </div>
    </Panel>
  );
}

function ContextPanel({ project, event }: { project: string; event: EventDetail }) {
  const raw = event.raw ?? {};
  const device = raw.device;
  const app = raw.app;
  return (
    <Panel title="Context">
      <div className="grid-2">
        <KV
          rows={[
            ['Occurred', <>{absTime(event.occurred_at)} <span className="muted">(client clock)</span></>],
            ['Received', absTime(event.received_at)],
            ['Release', event.release ? <Mono>{event.release}</Mono> : <span className="muted">not reported</span>],
            ['Environment', event.environment],
            ['Platform', <PlatformTag platform={event.platform} />],
            ['Session', event.session_id ? <Link className="mono" to={paths.session(project, event.session_id)}>{event.session_id}</Link> : <span className="muted">none; user activity before this event is unknown</span>],
            ['Trace', event.trace_id ? <Link className="mono" to={paths.trace(project, event.trace_id)}>{event.trace_id}</Link> : <span className="muted">none; the backend side cannot be linked by trace</span>],
            raw.operation_id ? ['Operation', <Link className="mono" to={paths.operation(project, raw.operation_id)}>{raw.operation_id}</Link>] : null,
            raw.request_id ? ['Request id', <Mono>{raw.request_id}</Mono>] : null,
            raw.subject_id ? ['Subject', <><Mono>{raw.subject_id}</Mono> <span className="muted">(unverified client claim)</span></>] : null,
            event.issue_id ? ['Issue', <Link className="mono" to={paths.issue(project, event.issue_id, event.event_id)}>{event.issue_id}</Link>] : null,
          ]}
        />
        <KV
          rows={[
            device?.model ? ['Device', device.model] : null,
            device?.os ? ['OS', [device.os, device.os_version].filter(Boolean).join(' ')] : null,
            device?.arch ? ['Architecture', device.arch] : null,
            typeof device?.api_level === 'number' ? ['API level', String(device.api_level)] : null,
            app?.version ? ['App version', [app.version, app.build ? `build ${app.build}` : null].filter(Boolean).join(', ')] : null,
            app?.runtime_version ? ['Runtime version', app.runtime_version] : null,
            app?.update_id ? ['OTA update', <Mono>{app.update_id}</Mono>] : null,
            typeof app?.is_embedded === 'boolean' ? ['Bundle', app.is_embedded ? 'embedded in the binary' : 'over-the-air update'] : null,
            ['Artifact set', event.artifact_set_id ? <Mono>{event.artifact_set_id}</Mono> : <span className="muted">not reported</span>],
            event.fingerprint ? ['Fingerprint', <Mono>{event.fingerprint}</Mono>] : null,
            ['Processing', event.processed ? `processed${event.derived_version !== null ? `, derived v${event.derived_version}` : ''}` : 'not processed yet'],
            event.raw_state === 'timeline_expired' ? ['Timeline copy', 'expired; the error copy is kept'] : null,
          ]}
        />
      </div>
    </Panel>
  );
}

/** Full detail of one event. Used on its own route and inside the issue page. */
export function EventView({ project, eventId, headingLevel = 2 }: { project: string; eventId: string; headingLevel?: 1 | 2 }) {
  const q = useQuery((signal) => api.getEvent(project, eventId, { signal }), [project, eventId]);
  if (q.loading && !q.data) return <div className="panel"><Loading rows={6} label="Loading event" /></div>;
  if (q.error) return <ErrorPanel error={q.error} what="event" onRetry={q.reload} />;
  if (!q.data) return null;

  const env = q.data;
  const event = env.data;
  const raw = event.raw ?? {};
  const exc = raw.exception;
  const first = event.derived?.exceptions?.[0] ?? exc?.values?.[0];
  const isError = event.kind === 'error' || event.kind === 'crash';
  const title = isError ? first?.type ?? (event.kind === 'crash' ? 'Crash' : 'Error') : event.name ?? kindLabel(String(event.kind ?? 'event'));
  const H = headingLevel === 1 ? 'h1' : 'h2';

  return (
    <div className="stack-gap" data-testid="event-view">
      <header className="page-head">
        <div style={{ minWidth: 0 }}>
          <H style={{ fontSize: headingLevel === 1 ? 21 : 17, fontWeight: 650, overflowWrap: 'anywhere' }}>{title}</H>
          {isError && first?.message && <p className="sub" style={{ color: 'var(--ink-2)', overflowWrap: 'anywhere', marginTop: 3 }}>{first.message}</p>}
          <div className="tags" style={{ marginTop: 8 }}>
            <Badge plain tone="outline">{kindLabel(String(event.kind ?? 'event'))}</Badge>
            <LevelBadge level={raw.level} />
            <PlatformTag platform={event.platform} />
            {isError && <SymbolicationBadge status={event.symbolication_status} />}
            {event.provisional && <ProvisionalBadge />}
            {exc && typeof exc.handled === 'boolean' && <Badge tone={exc.handled ? 'neutral' : 'bad'} plain>{exc.handled ? 'handled' : 'unhandled'}</Badge>}
            {exc?.fatal && <Badge tone="bad" plain>fatal</Badge>}
            {exc?.mechanism && <span className="muted" style={{ fontSize: 12.5 }}>captured via <Mono>{exc.mechanism}</Mono></span>}
            <span className="muted" style={{ fontSize: 12.5 }} title={absTime(event.occurred_at)}>{relTime(event.occurred_at)}</span>
          </div>
        </div>
        {headingLevel === 2 && <Link className="btn" to={paths.event(project, event.event_id)}>Open event page</Link>}
      </header>

      <Notices warnings={env.warnings} truncated={env.truncated} title="About this event" omitStanding={headingLevel === 2} />

      {isError && <StackTrace derived={event.derived} status={event.symbolication_status} rawException={exc} idPrefix={`st-${event.event_id.slice(-6)}`} />}
      {isError && <CrashPanel event={event} />}
      {isError && <ArtifactsPanel project={project} event={event} />}
      <ContextPanel project={project} event={event} />

      {raw.attributes && Object.keys(raw.attributes).length > 0 && (
        <Panel title="Attributes" hint="Sent by the application; shown as text">
          <JsonTree value={raw.attributes} />
        </Panel>
      )}
      {exc?.component_stack && (
        <Disclosure title="React component stack" hint="as reported by the runtime, not symbolicated">
          <pre className="block wrap">{exc.component_stack.replace(/^\n+/, '')}</pre>
        </Disclosure>
      )}
      {exc?.debug_images && exc.debug_images.length > 0 && (
        <Disclosure title="Debug images" hint={`${exc.debug_images.length} loaded binary images`}>
          <div className="table-wrap">
            <table className="data">
              <thead><tr><th>Name</th><th>Debug id</th><th>Arch</th><th>Load address</th></tr></thead>
              <tbody>
                {exc.debug_images.map((img, i) => (
                  <tr key={i}><td className="break">{img.name ?? '–'}</td><td className="mono break">{img.uuid ?? img.build_id ?? '–'}</td><td>{img.arch ?? '–'}</td><td className="mono">{img.image_addr ?? '–'}</td></tr>
                ))}
              </tbody>
            </table>
          </div>
        </Disclosure>
      )}
      <Disclosure title="Raw payload" hint="the immutable event as stored">
        <pre className="block">{JSON.stringify(event.raw as Json, null, 2)}</pre>
      </Disclosure>
      {env.evidence_refs.length > 0 && (
        <Disclosure title="Evidence references" hint={`${env.evidence_refs.length} ids an agent can cite`}>
          <ul className="mono" style={{ fontSize: 12, display: 'flex', flexDirection: 'column', gap: 2 }}>
            {env.evidence_refs.map((r) => <li key={r} className="break">{r}</li>)}
          </ul>
        </Disclosure>
      )}
    </div>
  );
}
