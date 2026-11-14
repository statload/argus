import { useEffect, useId, useRef, useState, type FormEvent } from 'react';
import { Link } from 'react-router';
import { ApiError, api, type Json, type AlertChannel, type AlertDeliveryState, type AlertRule, type AlertRuleInput, type AlertTrigger, type DependencySystem, type PriorityLevel } from '../api';
import { useAuth } from '../auth';
import { useProject } from '../components/Shell';
import { DeliveryLine, DeliveryToggle, RuleDeliveryEditor } from '../components/NoiseControls';
import { Badge, ConfirmDelete, Empty, ErrorPanel, FormField, Loading, Mono, Notices, Panel, Time } from '../components/ui';
import { fmtInt, fmtSeconds } from '../lib/format';
import { fmtMs, fmtRate, systemLabel } from './DependenciesPage';
import type { Tone } from '../lib/frames';
import { paths } from '../lib/paths';
import { useQuery } from '../lib/useQuery';

const TRIGGER_LABEL: Record<AlertTrigger, string> = { new_issue: 'New issue', regression: 'Regression', monitor: 'Monitor incident', dependency: 'Dependency', priority: 'An issue becomes urgent',
  monitoring_unproven: 'Monitoring of a release is not proven' };
const TRIGGER_HINT: Record<AlertTrigger, string> = {
  new_issue: 'An error is grouped into a new issue',
  regression: 'A resolved issue is seen again',
  monitor: 'Every incident of a scheduled job: missed, failed or timed out',
  dependency: 'A database, cache or HTTP call shape crosses an error-rate or p95 threshold',
  priority: 'An issue rises to urgent priority: announced once per issue, until it is resolved',
  monitoring_unproven: 'A release has been live with traffic, but Argus has not proven it receives its errors: announced once per release and app',
};
/** Triggers about an issue, so the event level and the priority filter apply (docs/adr/0038: a release check has neither). */
const hasLevel = (t: string) => t !== 'dependency' && t !== 'monitoring_unproven';
/** `min_priority`: '' = any priority (docs/adr/0037). */
const MIN_PRIORITY: Array<{ value: '' | PriorityLevel; label: string }> = [
  { value: '', label: 'Any priority' }, { value: 'urgent', label: 'Urgent' }, { value: 'high', label: 'High and above' },
  { value: 'medium', label: 'Medium and above' }, { value: 'low', label: 'Low and above' },
];
const minPriorityText = (p: PriorityLevel | null | undefined) => (p ? `priority ${MIN_PRIORITY.find((m) => m.value === p)?.label.toLowerCase() ?? p}` : null);
const DEP_SYSTEMS: DependencySystem[] = ['postgresql', 'redis', 'http'];
/** Triggers whose incidents end, so a recovery message means something. */
const RECOVERS: AlertTrigger[] = ['monitor', 'dependency'];
const DEP_P95_MAX_MS = 60_000;
const CHANNEL_LABEL: Record<AlertChannel, string> = { webhook: 'Webhook', slack: 'Slack', email: 'E-mail' };
const LEVELS = ['debug', 'info', 'warning', 'error', 'fatal'];

const DELIVERY_TONE: Record<AlertDeliveryState, Tone> = { sent: 'good', pending: 'neutral', retry: 'warn', dead: 'bad' };
const DELIVERY_LABEL: Record<AlertDeliveryState, string> = { sent: 'Sent', pending: 'Pending', retry: 'Retrying', dead: 'Gave up' };
const DELIVERY_ORDER: AlertDeliveryState[] = ['sent', 'pending', 'retry', 'dead'];

function DeliveryBadge({ state }: { state: string }) {
  const known = state in DELIVERY_LABEL ? (state as AlertDeliveryState) : null;
  return <Badge tone={known ? DELIVERY_TONE[known] : 'neutral'}>{known ? DELIVERY_LABEL[known] : state}</Badge>;
}

/** What read APIs give of the target: the URL host, or masked addresses. Never the URL or the secret. */
function Target({ rule }: { rule: AlertRule }) {
  if (rule.channel === 'email') {
    const to = rule.email_to ?? [];
    return to.length === 0 ? <span className="muted">no recipients</span> : <><Mono>{to.join(', ')}</Mono><div className="cell-sub">addresses are masked</div></>;
  }
  return <>{rule.webhook_host ? <Mono>{rule.webhook_host}</Mono> : <span className="muted">host unknown</span>}<div className="cell-sub">URL path is hidden</div></>;
}

/** The thresholds of a dependency rule, in one line. */
export function DependencyThresholds({ rule }: { rule: AlertRule }) {
  const parts: string[] = [];
  if (typeof rule.dep_error_rate === 'number') parts.push(`error rate at least ${fmtRate(rule.dep_error_rate)}`);
  if (typeof rule.dep_p95_ms === 'number') parts.push(`p95 at least ${fmtMs(rule.dep_p95_ms)}`);
  const breach = parts.length > 0 ? parts.join(' or ') : 'no threshold reported';
  const calls = typeof rule.dep_min_calls === 'number' ? `${fmtInt(rule.dep_min_calls)} calls` : 'the minimum number of calls';
  const window = typeof rule.dep_window_secs === 'number' ? fmtSeconds(rule.dep_window_secs) : 'the window';
  return (
    <div className="cell-sub" data-testid="dep-thresholds">
      {breach}, with at least {calls} in {window} · {rule.dep_system ? systemLabel(rule.dep_system) : 'every system'}
    </div>
  );
}

function DeliveryCounts({ rule }: { rule: AlertRule }) {
  const counts = rule.deliveries ?? {};
  const shown = DELIVERY_ORDER.filter((s) => (counts[s] ?? 0) > 0);
  if (shown.length === 0) return <span className="muted">none yet</span>;
  return <span>{shown.map((s) => `${fmtInt(counts[s])} ${DELIVERY_LABEL[s].toLowerCase()}`).join(', ')}</span>;
}

// ---- deliveries of one rule -------------------------------------------------------------------

function Deliveries({ project, rule, onClose }: { project: string; rule: AlertRule; onClose: () => void }) {
  const q = useQuery((signal) => api.alertDeliveries(project, rule.id, { signal }), [project, rule.id]);
  const ref = useRef<HTMLElement>(null);
  const rows = q.data?.data ?? [];
  useEffect(() => { ref.current?.focus(); }, [rule.id]);

  return (
    <section className="panel" aria-label={`Deliveries of ${rule.name}`} tabIndex={-1} ref={ref}>
      <div className="panel-head">
        <div style={{ display: 'flex', flexWrap: 'wrap', gap: '4px 10px', alignItems: 'baseline', minWidth: 0 }}>
          <h2>Deliveries of {rule.name}</h2>
          <span className="hint">newest first, at most 100</span>
        </div>
        <div className="actions">
          <button type="button" className="btn btn-quiet" onClick={q.reload}>Refresh</button>
          <button type="button" className="btn btn-quiet" onClick={onClose}>Close</button>
        </div>
      </div>
      <div className="panel-flush">
        {q.error ? <div style={{ padding: 14 }}><ErrorPanel error={q.error} what="delivery list" onRetry={q.reload} /></div>
          : !q.data ? <Loading rows={3} label="Loading deliveries" />
          : rows.length === 0 ? <Empty title="No deliveries yet">Nothing has matched this rule so far. A delivery is recorded for every message the rule tries to send.</Empty>
          : (
            <div className="table-wrap">
              <table className="data">
                <thead><tr><th>Created</th><th>Status</th><th className="num">Attempts</th><th className="num">Response code</th><th>Error</th><th>Sent</th><th>Issue</th></tr></thead>
                <tbody>
                  {rows.map((d) => (
                    <tr key={d.id}>
                      <td><Time iso={d.created_at} /></td>
                      <td><DeliveryBadge state={d.state} /><div className="cell-sub">{d.trigger === 'test' ? 'Test message' : TRIGGER_LABEL[d.trigger as AlertTrigger] ?? d.trigger}</div></td>
                      <td className="num">{fmtInt(d.attempts)}</td>
                      <td className="num">{d.response_status === null ? <span className="muted">none</span> : <span className="mono">{d.response_status}</span>}</td>
                      <td style={{ minWidth: 200 }}>{d.last_error ? <span className="break">{d.last_error}</span> : <span className="muted">none</span>}</td>
                      <td>{d.sent_at ? <Time iso={d.sent_at} /> : <span className="muted">not sent</span>}</td>
                      <td>{d.issue_id ? <Link to={paths.issue(project, d.issue_id)}>Open issue</Link> : <span className="muted">{d.trigger === 'test' ? 'test, no issue' : 'none'}</span>}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
      </div>
      {q.data && <div style={{ padding: '0 14px 12px' }}><Notices warnings={q.data.warnings} truncated={q.data.truncated || rows.length >= 100} truncatedText="Only the 100 newest deliveries are listed." title="About these deliveries" /></div>}
    </section>
  );
}

// ---- the secret, once -------------------------------------------------------------------------

function SecretOnce({ secret, ruleName, onDismiss }: { secret: string; ruleName: string; onDismiss: () => void }) {
  const [copied, setCopied] = useState<'no' | 'yes' | 'failed'>('no');
  const ref = useRef<HTMLElement>(null);
  useEffect(() => { ref.current?.focus(); }, []);

  async function copy() {
    try {
      await navigator.clipboard.writeText(secret);
      setCopied('yes');
    } catch {
      setCopied('failed');
    }
  }

  return (
    <section className="secret-once" aria-label="Signing secret, shown once" tabIndex={-1} ref={ref}>
      <h2>Signing secret of {ruleName}: shown once</h2>
      <code data-testid="signing-secret">{secret}</code>
      <p>
        <b>Copy it now.</b> This is the only time the secret is shown: it is not in the rule list and cannot be read again. If it is lost, delete the rule and
        create a new one. Your endpoint verifies <span className="mono">X-Argus-Signature</span>, the SHA-256 HMAC of <span className="mono">{'"{X-Argus-Timestamp}.{body}"'}</span> with
        this secret, and de-duplicates on <span className="mono">X-Argus-Delivery</span> (delivery is at-least-once).
      </p>
      <div className="actions">
        <button type="button" className="btn btn-primary" onClick={() => void copy()}>Copy secret</button>
        <button type="button" className="btn" onClick={onDismiss}>I have stored it</button>
        <span role="status" style={{ fontSize: 13 }}>
          {copied === 'yes' ? 'Copied to the clipboard.' : copied === 'failed' ? 'The browser refused clipboard access. Select the secret and copy it by hand.' : ''}
        </span>
      </div>
    </section>
  );
}

// ---- create -----------------------------------------------------------------------------------

interface Draft {
  name: string; trigger: AlertTrigger; channel: AlertChannel; url: string; emails: string; minLevel: string; minPriority: '' | PriorityLevel; environment: string; cooldown: string;
  notifyRecovery: boolean;
  /** Dependency thresholds as typed: error rate in percent, window in minutes. */
  depErrorPct: string; depP95: string; depMinCalls: string; depWindowMin: string; depSystem: DependencySystem | 'any';
}
const EMPTY: Draft = {
  name: '', trigger: 'new_issue', channel: 'webhook', url: '', emails: '', minLevel: 'error', minPriority: '', environment: '', cooldown: '3600',
  notifyRecovery: false, depErrorPct: '', depP95: '', depMinCalls: '20', depWindowMin: '10', depSystem: 'any',
};
type Field = 'name' | 'target' | 'minLevel' | 'cooldown' | 'depErrorRate' | 'depP95' | 'depMinCalls' | 'depWindow' | 'depThreshold';

const WINDOW_MINUTES = Array.from({ length: 12 }, (_, i) => (i + 1) * 5);
type DepFields = Pick<AlertRuleInput, 'dep_error_rate' | 'dep_p95_ms' | 'dep_min_calls' | 'dep_window_secs' | 'dep_system'>;

/** The dependency part of the body, or the first rule it breaks (the server's rules). */
export function dependencyFields(d: Pick<Draft, 'depErrorPct' | 'depP95' | 'depMinCalls' | 'depWindowMin' | 'depSystem'>): DepFields | { field: Field; text: string } {
  const pct = d.depErrorPct.trim();
  const p95 = d.depP95.trim();
  if (pct === '' && p95 === '') return { field: 'depThreshold', text: 'A dependency rule needs at least one threshold: an error rate, a p95 latency, or both.' };
  const out: DepFields = {};
  if (pct !== '') {
    const v = Number(pct);
    if (!Number.isFinite(v) || v <= 0 || v > 100) return { field: 'depErrorRate', text: 'Error rate must be more than 0% and at most 100%.' };
    out.dep_error_rate = Number((v / 100).toPrecision(12));
  }
  if (p95 !== '') {
    const v = Number(p95);
    if (!Number.isFinite(v) || v <= 0 || v > DEP_P95_MAX_MS) return { field: 'depP95', text: `p95 must be more than 0 and at most ${fmtInt(DEP_P95_MAX_MS)} ms.` };
    out.dep_p95_ms = v;
  }
  const calls = Number(d.depMinCalls.trim() === '' ? '20' : d.depMinCalls);
  if (!Number.isInteger(calls) || calls < 1 || calls > 1_000_000) return { field: 'depMinCalls', text: 'Minimum calls must be a whole number from 1 to 1,000,000.' };
  out.dep_min_calls = calls;
  const minutes = Number(d.depWindowMin);
  if (!Number.isInteger(minutes) || minutes < 5 || minutes > 60 || minutes % 5 !== 0) return { field: 'depWindow', text: 'Window must be 5 to 60 minutes, in steps of 5.' };
  out.dep_window_secs = minutes * 60;
  out.dep_system = d.depSystem === 'any' ? null : d.depSystem;
  return out;
}

/** Which input an `invalid_rule` message is about. The message itself is shown verbatim. */
function fieldOf(message: string): Field | null {
  if (message.startsWith('name')) return 'name';
  if (message.includes('webhook_url') || message.includes('email_to')) return 'target';
  if (message.includes('min_level')) return 'minLevel';
  if (message.includes('cooldown_secs')) return 'cooldown';
  if (message.includes('dep_error_rate') && message.includes('dep_p95_ms')) return 'depThreshold';
  if (message.includes('dep_error_rate')) return 'depErrorRate';
  if (message.includes('dep_p95_ms')) return 'depP95';
  if (message.includes('dep_min_calls')) return 'depMinCalls';
  if (message.includes('dep_window_secs')) return 'depWindow';
  return null;
}

type FormError = { kind: 'field'; text: string; field: Field | null } | { kind: 'no-email'; text: string } | { kind: 'other'; text: string };

function RuleForm({ project, onCreated }: { project: string; onCreated: (name: string, secret: string | null, warnings: string[]) => void }) {
  const [d, setD] = useState<Draft>(EMPTY);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<FormError | null>(null);
  const errorId = useId();
  const set = (patch: Partial<Draft>) => setD((prev) => ({ ...prev, ...patch }));

  async function submit(e: FormEvent) {
    e.preventDefault();
    const isDep = d.trigger === 'dependency';
    const dep = isDep ? dependencyFields(d) : null;
    if (dep && 'field' in dep) {
      setError({ kind: 'field', text: dep.text, field: dep.field });
      return;
    }
    const body: AlertRuleInput = {
      name: d.name.trim(),
      trigger: d.trigger,
      channel: d.channel,
      ...(d.channel === 'email'
        ? { email_to: d.emails.split(/[\s,;]+/).map((a) => a.trim()).filter(Boolean) }
        : { webhook_url: d.url.trim() }),
      // A dependency breach and a release's monitoring check have no event level.
      min_level: hasLevel(d.trigger) ? d.minLevel : undefined,
      ...(d.minPriority && hasLevel(d.trigger) ? { min_priority: d.minPriority } : {}),
      environment: d.environment.trim() || undefined,
      cooldown_secs: d.cooldown.trim() === '' ? undefined : Number(d.cooldown),
      ...(RECOVERS.includes(d.trigger) && d.notifyRecovery ? { notify_recovery: true } : {}),
      ...(dep ?? {}),
    };
    setBusy(true);
    setError(null);
    try {
      const env = await api.createAlertRule(project, body);
      setD(EMPTY);
      onCreated(body.name, env.data.signing_secret ?? null, env.warnings);
    } catch (err) {
      const failure = err instanceof ApiError ? err : null;
      if (failure?.code === 'email_not_configured') setError({ kind: 'no-email', text: failure.message });
      else if (failure?.code === 'invalid_rule') setError({ kind: 'field', text: failure.message, field: fieldOf(failure.message) });
      else if (failure?.status === 403) setError({ kind: 'other', text: `You cannot create alert rules: ${failure.message}.` });
      else setError({ kind: 'other', text: `The rule was not created: ${failure?.message ?? 'unexpected error'}.` });
    } finally {
      setBusy(false);
    }
  }

  const fieldError = error?.kind === 'field' ? error : null;
  const invalid = (f: Field) => (fieldError?.field === f ? { 'aria-invalid': true as const, 'aria-describedby': errorId } : {});
  const at = (f: Field) => ({ error: fieldError?.field === f ? fieldError.text : null, errorId });

  return (
    <Panel title="Create an alert rule" hint="one channel per rule; trigger and channel cannot be changed later">
      <form onSubmit={submit} noValidate>
        <div className="form-grid">
          <FormField label="Name" {...at('name')}>
            <input className="input" value={d.name} onChange={(e) => set({ name: e.target.value })} placeholder="New issues to #oncall" maxLength={100} autoComplete="off" required {...invalid('name')} />
          </FormField>
          <FormField label="Trigger" hint={TRIGGER_HINT[d.trigger]}>
            <select value={d.trigger} onChange={(e) => { set({ trigger: e.target.value as AlertTrigger }); setError(null); }}>
              {(Object.keys(TRIGGER_LABEL) as AlertTrigger[]).map((t) => <option key={t} value={t}>{TRIGGER_LABEL[t]}</option>)}
            </select>
          </FormField>
          <FormField label="Channel" hint={d.channel === 'webhook' ? 'JSON summary, HMAC-signed; the signing secret is shown once after creating' : d.channel === 'slack' ? 'A compact message through a Slack incoming webhook' : 'Plain text; needs SMTP configured on the server'}>
            <select value={d.channel} onChange={(e) => { set({ channel: e.target.value as AlertChannel }); setError(null); }}>
              {(Object.keys(CHANNEL_LABEL) as AlertChannel[]).map((c) => <option key={c} value={c}>{CHANNEL_LABEL[c]}</option>)}
            </select>
          </FormField>
          {d.channel === 'email' ? (
            <FormField className="wide" label="E-mail recipients" hint="1 to 10 addresses, separated by commas or new lines" {...at('target')}>
              <textarea className="input mono" rows={2} value={d.emails} onChange={(e) => set({ emails: e.target.value })} placeholder="oncall@example.com, team@example.com" required {...invalid('target')} />
            </FormField>
          ) : (
            <FormField className="wide" label={d.channel === 'slack' ? 'Slack webhook URL' : 'Webhook URL'} hint="https only, without credentials in the URL. After saving only the host is shown." {...at('target')}>
              <input className="input mono" type="url" value={d.url} onChange={(e) => set({ url: e.target.value })} placeholder={d.channel === 'slack' ? 'https://hooks.slack.com/services/…' : 'https://example.com/hooks/argus'} maxLength={2000} autoComplete="off" required {...invalid('target')} />
            </FormField>
          )}
          {d.trigger === 'dependency' ? (
            <>
              <FormField label="Error rate at least (%)" hint="Fires when this share of calls fails; empty: no error-rate threshold" {...at('depErrorRate')}>
                <input className="input" type="number" inputMode="decimal" min={0} max={100} step="any" value={d.depErrorPct} onChange={(e) => set({ depErrorPct: e.target.value })} placeholder="5" {...invalid('depErrorRate')} />
              </FormField>
              <FormField label="p95 at least (ms)" hint={`Fires when the 95th percentile latency reaches this; up to ${fmtInt(DEP_P95_MAX_MS)} ms; empty: no latency threshold`} {...at('depP95')}>
                <input className="input" type="number" inputMode="decimal" min={0} max={DEP_P95_MAX_MS} step="any" value={d.depP95} onChange={(e) => set({ depP95: e.target.value })} placeholder="2000" {...invalid('depP95')} />
              </FormField>
              <FormField label="Minimum calls" hint="Fewer calls than this in the window never fire; 1 to 1,000,000" {...at('depMinCalls')}>
                <input className="input" type="number" inputMode="numeric" min={1} max={1_000_000} step={1} value={d.depMinCalls} onChange={(e) => set({ depMinCalls: e.target.value })} {...invalid('depMinCalls')} />
              </FormField>
              <FormField label="Window (minutes)" hint="Calls are counted over this window" {...at('depWindow')}>
                <select value={d.depWindowMin} onChange={(e) => set({ depWindowMin: e.target.value })} {...invalid('depWindow')}>
                  {WINDOW_MINUTES.map((m) => <option key={m} value={String(m)}>{m}</option>)}
                </select>
              </FormField>
              <FormField label="System">
                <select value={d.depSystem} onChange={(e) => set({ depSystem: e.target.value as Draft['depSystem'] })}>
                  <option value="any">Any system</option>
                  {DEP_SYSTEMS.map((sys) => <option key={sys} value={sys}>{systemLabel(sys)}</option>)}
                </select>
              </FormField>
            </>
          ) : hasLevel(d.trigger) && (
            <>
              <FormField label="Minimum level" {...at('minLevel')}>
                <select value={d.minLevel} onChange={(e) => set({ minLevel: e.target.value })} {...invalid('minLevel')}>
                  {LEVELS.map((l) => <option key={l} value={l}>{l}</option>)}
                </select>
              </FormField>
              <FormField label="Only for priority at least" hint="Issues below it send nothing through this rule">
                <select value={d.minPriority} onChange={(e) => set({ minPriority: e.target.value as Draft['minPriority'] })}>
                  {MIN_PRIORITY.map((m) => <option key={m.value} value={m.value}>{m.label}</option>)}
                </select>
              </FormField>
            </>
          )}
          <FormField label="Environment (optional)" hint="Empty: every environment">
            <input className="input mono" value={d.environment} onChange={(e) => set({ environment: e.target.value })} placeholder="production" autoComplete="off" />
          </FormField>
          <FormField label="Cooldown (seconds)" hint="At most one message per rule and issue in this window; 60 to 604800" {...at('cooldown')}>
            <input className="input" type="number" inputMode="numeric" min={60} max={604800} step={1} value={d.cooldown} onChange={(e) => set({ cooldown: e.target.value })} {...invalid('cooldown')} />
          </FormField>
          {RECOVERS.includes(d.trigger) && (
            <label className="check"><input type="checkbox" checked={d.notifyRecovery} onChange={(e) => set({ notifyRecovery: e.target.checked })} /> Also notify on recovery</label>
          )}
        </div>
        {fieldError?.field === 'depThreshold' && <p className="form-error" role="alert" id={errorId} style={{ marginTop: 10 }}>{fieldError.text}</p>}
        <div className="actions" style={{ marginTop: 12 }}>
          <button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Creating…' : 'Create rule'}</button>
        </div>
        {error?.kind === 'no-email' && (
          <div className="form-error" role="alert" style={{ marginTop: 10 }}>
            <b>E-mail is not set up on this server.</b> The rule was not created. A server administrator has to configure SMTP
            (<span className="mono">ARGUS_SMTP_HOST</span> and <span className="mono">ARGUS_SMTP_FROM</span>) before e-mail rules can exist. Webhook and Slack rules work without it.
          </div>
        )}
        {((error?.kind === 'field' && error.field === null) || error?.kind === 'other') && <p className="form-error" role="alert" style={{ marginTop: 10 }}>{error.text}</p>}
      </form>
    </Panel>
  );
}

// ---- edit -------------------------------------------------------------------------------------

function editDraft(r: AlertRule): Draft & { enabled: boolean; rotate: boolean } {
  return {
    ...EMPTY,
    name: r.name, trigger: r.trigger as AlertTrigger, channel: r.channel as AlertChannel, url: '', emails: '', minLevel: r.min_level ?? 'error', minPriority: r.min_priority ?? '',
    environment: r.environment ?? '', cooldown: String(r.cooldown_secs), notifyRecovery: r.notify_recovery === true,
    depErrorPct: typeof r.dep_error_rate === 'number' ? String(Number((r.dep_error_rate * 100).toPrecision(12))) : '',
    depP95: typeof r.dep_p95_ms === 'number' ? String(r.dep_p95_ms) : '',
    depMinCalls: typeof r.dep_min_calls === 'number' ? String(r.dep_min_calls) : '20',
    depWindowMin: typeof r.dep_window_secs === 'number' ? String(r.dep_window_secs / 60) : '10',
    depSystem: (r.dep_system as DependencySystem | null) ?? 'any',
    enabled: r.enabled, rotate: false,
  };
}

/** Changes a rule in place (PATCH): only what differs from the stored rule is sent. */
function EditRule({ project, rule, onSaved, onClose }: { project: string; rule: AlertRule; onSaved: (text: string, secret: string | null, warnings: string[]) => void; onClose: () => void }) {
  const [d, setD] = useState(() => editDraft(rule));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ref = useRef<HTMLElement>(null);
  useEffect(() => { ref.current?.focus(); }, [rule.id]);
  const set = (patch: Partial<typeof d>) => setD((prev) => ({ ...prev, ...patch }));
  const base = editDraft(rule);
  const isDep = rule.trigger === 'dependency';

  async function submit(e: FormEvent) {
    e.preventDefault();
    const body: Record<string, Json> = {};
    if (d.name.trim() !== base.name) body.name = d.name.trim();
    if (d.enabled !== base.enabled) body.enabled = d.enabled;
    if (hasLevel(rule.trigger) && d.minLevel !== base.minLevel) body.min_level = d.minLevel;
    if (hasLevel(rule.trigger) && d.minPriority !== base.minPriority) body.min_priority = d.minPriority === '' ? null : d.minPriority;
    if (d.environment.trim() !== base.environment) body.environment = d.environment.trim() === '' ? null : d.environment.trim();
    if (d.cooldown.trim() !== base.cooldown) body.cooldown_secs = Number(d.cooldown);
    if (RECOVERS.includes(rule.trigger as AlertTrigger) && d.notifyRecovery !== base.notifyRecovery) body.notify_recovery = d.notifyRecovery;
    if (rule.channel === 'email' && d.emails.trim()) body.email_to = d.emails.split(/[\s,;]+/).map((a) => a.trim()).filter(Boolean);
    if (rule.channel !== 'email' && d.url.trim()) body.webhook_url = d.url.trim();
    if (rule.channel === 'webhook' && d.rotate) body.rotate_signing_secret = true;
    if (isDep) {
      const dep = dependencyFields(d);
      if ('field' in dep) { setError(dep.text); return; }
      if (d.depErrorPct !== base.depErrorPct) body.dep_error_rate = dep.dep_error_rate ?? null;
      if (d.depP95 !== base.depP95) body.dep_p95_ms = dep.dep_p95_ms ?? null;
      if (d.depMinCalls !== base.depMinCalls) body.dep_min_calls = dep.dep_min_calls ?? 20;
      if (d.depWindowMin !== base.depWindowMin) body.dep_window_secs = dep.dep_window_secs ?? 600;
      if (d.depSystem !== base.depSystem) body.dep_system = dep.dep_system ?? null;
    }
    if (Object.keys(body).length === 0) { setError('Nothing was changed.'); return; }
    setBusy(true);
    setError(null);
    try {
      const env = await api.patchAlertRule(project, rule.id, body);
      onSaved(`Alert rule ${env.data.rule?.name ?? rule.name} saved.`, env.data.signing_secret ?? null, env.warnings);
    } catch (err) {
      const f = err instanceof ApiError ? err : null;
      setError(f?.status === 403 ? `You cannot change alert rules: ${f.message}.` : `Not saved: ${f?.message ?? 'unexpected error'}.`);
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="panel" aria-label={`Edit ${rule.name}`} tabIndex={-1} ref={ref}>
      <div className="panel-head">
        <h2>Edit {rule.name}</h2>
        <button type="button" className="btn btn-quiet" onClick={onClose}>Close</button>
      </div>
      <form className="panel-body" onSubmit={(e) => void submit(e)} noValidate onKeyDown={(e) => { if (e.key === 'Escape') onClose(); }}>
        <div className="form-grid">
          <FormField label="Name"><input className="input" value={d.name} onChange={(e) => set({ name: e.target.value })} maxLength={100} /></FormField>
          <label className="check"><input type="checkbox" checked={d.enabled} onChange={(e) => set({ enabled: e.target.checked })} /> Rule is on (sends messages)</label>
          {hasLevel(rule.trigger) && (
            <>
              <FormField label="Minimum level"><select value={d.minLevel} onChange={(e) => set({ minLevel: e.target.value })}>{LEVELS.map((l) => <option key={l} value={l}>{l}</option>)}</select></FormField>
              <FormField label="Only for priority at least">
                <select value={d.minPriority} onChange={(e) => set({ minPriority: e.target.value as Draft['minPriority'] })}>{MIN_PRIORITY.map((m) => <option key={m.value} value={m.value}>{m.label}</option>)}</select>
              </FormField>
            </>
          )}
          <FormField label="Environment" hint="Empty: every environment"><input className="input mono" value={d.environment} onChange={(e) => set({ environment: e.target.value })} /></FormField>
          <FormField label="Cooldown (seconds)" hint="60 to 604800"><input className="input" type="number" min={60} max={604800} value={d.cooldown} onChange={(e) => set({ cooldown: e.target.value })} /></FormField>
          {rule.channel === 'email' ? (
            <FormField className="wide" label="New recipients" hint="Leave empty to keep the current ones (they are not shown in full)"><textarea className="input mono" rows={2} value={d.emails} onChange={(e) => set({ emails: e.target.value })} /></FormField>
          ) : (
            <FormField className="wide" label="New target URL" hint={`Leave empty to keep the current one (${rule.webhook_host ?? 'host unknown'})`}><input className="input mono" type="url" value={d.url} onChange={(e) => set({ url: e.target.value })} maxLength={2000} /></FormField>
          )}
          {isDep && (
            <>
              <FormField label="Error rate at least (%)"><input className="input" type="number" step="any" value={d.depErrorPct} onChange={(e) => set({ depErrorPct: e.target.value })} /></FormField>
              <FormField label="p95 at least (ms)"><input className="input" type="number" step="any" value={d.depP95} onChange={(e) => set({ depP95: e.target.value })} /></FormField>
              <FormField label="Minimum calls"><input className="input" type="number" value={d.depMinCalls} onChange={(e) => set({ depMinCalls: e.target.value })} /></FormField>
              <FormField label="Window (minutes)"><select value={d.depWindowMin} onChange={(e) => set({ depWindowMin: e.target.value })}>{WINDOW_MINUTES.map((m) => <option key={m} value={String(m)}>{m}</option>)}</select></FormField>
            </>
          )}
          {RECOVERS.includes(rule.trigger as AlertTrigger) && <label className="check"><input type="checkbox" checked={d.notifyRecovery} onChange={(e) => set({ notifyRecovery: e.target.checked })} /> Also notify on recovery</label>}
          {rule.channel === 'webhook' && <label className="check"><input type="checkbox" checked={d.rotate} onChange={(e) => set({ rotate: e.target.checked })} /> New signing secret (the old one stops working)</label>}
        </div>
        <div className="actions" style={{ marginTop: 12 }}>
          <button type="submit" className="btn btn-primary" disabled={busy}>{busy ? 'Saving…' : 'Save changes'}</button>
          <button type="button" className="btn" onClick={onClose}>Cancel</button>
        </div>
        {error && <p className="form-error" role="alert" style={{ marginTop: 10 }}>{error}</p>}
      </form>
    </section>
  );
}

function TestButton({ project, rule, onSent }: { project: string; rule: AlertRule; onSent: (text: string, ok: boolean) => void }) {
  const [busy, setBusy] = useState(false);
  async function send() {
    setBusy(true);
    try {
      await api.testAlertRule(project, rule.id);
      onSent(`Test message of ${rule.name} queued. Its result appears in the deliveries within seconds.`, true);
    } catch (e) {
      const f = e instanceof ApiError ? e : null;
      onSent(f?.code === 'test_too_soon' ? `A test message of ${rule.name} was sent less than a minute ago; see its deliveries.` : f?.code === 'rule_disabled' ? `${rule.name} is off: turn it on to send a test message.` : `No test message was sent: ${f?.message ?? 'unexpected error'}.`, false);
    } finally {
      setBusy(false);
    }
  }
  return <button type="button" className="btn" disabled={busy || !rule.enabled} title={rule.enabled ? undefined : 'Turn the rule on to send a test'} aria-label={`Send a test message for ${rule.name}`} onClick={() => void send()}>{busy ? 'Sending…' : 'Send test'}</button>;
}

// ---- page -------------------------------------------------------------------------------------

export function AlertRulesPage() {
  const project = useProject();
  const { canWrite } = useAuth();
  const q = useQuery((signal) => api.listAlertRules(project, { signal }), [project]);
  const [openRule, setOpenRule] = useState<string | null>(null);
  const [done, setDone] = useState<{ text: string; warnings: string[] } | null>(null);
  // Kept in memory only, until dismissed or the page is left. Never stored.
  const [secret, setSecret] = useState<{ value: string; rule: string } | null>(null);
  const doneRef = useRef<HTMLParagraphElement>(null);
  const toggles = useRef(new Map<string, HTMLButtonElement>());

  useEffect(() => { if (done && !secret) doneRef.current?.focus(); }, [done, secret]);
  useEffect(() => { setDone(null); setSecret(null); setOpenRule(null); }, [project]);

  const [editRule, setEditRule] = useState<string | null>(null);
  const [timingRule, setTimingRule] = useState<string | null>(null);
  const [testMsg, setTestMsg] = useState<{ text: string; ok: boolean } | null>(null);
  const rules = q.data?.data ?? [];
  const shown = rules.find((r) => r.id === openRule) ?? null;
  const editing = rules.find((r) => r.id === editRule) ?? null;
  const closeDeliveries = () => { const id = openRule; setOpenRule(null); if (id) toggles.current.get(id)?.focus(); };

  return (
    <>
      <header className="page-head">
        <div><h1>Alert rules</h1><p className="sub">Nothing is sent to anyone unless a rule exists. Each rule sends to one channel.</p></div>
      </header>
      {secret && <SecretOnce key={secret.value} secret={secret.value} ruleName={secret.rule} onDismiss={() => setSecret(null)} />}
      {done && <p className="toast" role="status" tabIndex={-1} ref={doneRef}>{done.text}</p>}
      {done && done.warnings.length > 0 && <Notices warnings={done.warnings} title="About this change" />}

      {q.error ? <ErrorPanel error={q.error} what="alert rule list" onRetry={q.reload} />
        : !q.data ? <div className="panel"><Loading rows={4} label="Loading alert rules" /></div>
        : (
          <>
            <Panel title="All rules" hint="oldest first" flush>
              {rules.length === 0 ? (
                <Empty title="No alert rules yet">
                  Without a rule nobody is notified: issues and monitor incidents only show up in this dashboard.
                  {canWrite ? ' Create a rule below to send new issues, regressions, monitor incidents or dependency breaches to a webhook, Slack or e-mail.' : ''}
                </Empty>
              ) : (
                <div className="table-wrap">
                  <table className="data">
                    <thead><tr><th>Rule</th><th>Trigger</th><th>Channel</th><th>Target</th><th>State</th><th>Deliveries</th><th><span className="sr-only">Actions</span></th></tr></thead>
                    <tbody>
                      {rules.map((r) => (
                        <tr key={r.id}>
                          <td>
                            <span className="break">{r.name}</span>
                            <div className="cell-sub">
                              {!hasLevel(r.trigger) ? null : <>level {r.min_level} and above · </>}{minPriorityText(r.min_priority) ? <>{minPriorityText(r.min_priority)} · </> : null}{r.environment ? <>environment <span className="mono">{r.environment}</span></> : 'every environment'} · cooldown {fmtSeconds(r.cooldown_secs)}
                              {r.notify_recovery ? ' · recovery messages' : ''}
                            </div>
                            {r.trigger === 'dependency' && <DependencyThresholds rule={r} />}
                            <DeliveryLine rule={r} />
                          </td>
                          <td>{TRIGGER_LABEL[r.trigger] ?? r.trigger}</td>
                          <td>{CHANNEL_LABEL[r.channel] ?? r.channel}</td>
                          <td><Target rule={r} /></td>
                          <td><Badge tone={r.enabled ? 'good' : 'outline'}>{r.enabled ? 'Enabled' : 'Disabled'}</Badge></td>
                          <td><DeliveryCounts rule={r} /></td>
                          <td>
                            <div className="actions" style={{ flexWrap: 'nowrap', alignItems: 'flex-start' }}>
                              <button
                                type="button"
                                className="btn"
                                aria-expanded={openRule === r.id}
                                aria-label={`Deliveries of ${r.name}`}
                                ref={(el) => { if (el) toggles.current.set(r.id, el); else toggles.current.delete(r.id); }}
                                onClick={() => setOpenRule(openRule === r.id ? null : r.id)}
                              >
                                Deliveries
                              </button>
                              {canWrite && (
                                <TestButton project={project} rule={r} onSent={(text, ok) => { setTestMsg({ text, ok }); if (ok) setOpenRule(r.id); q.reload(); }} />
                              )}
                              <DeliveryToggle rule={r} open={timingRule === r.id} onToggle={() => setTimingRule(timingRule === r.id ? null : r.id)} />
                              {canWrite && (
                                <button type="button" className="btn" aria-expanded={editRule === r.id} aria-label={`Edit ${r.name}`} onClick={() => setEditRule(editRule === r.id ? null : r.id)}>Edit</button>
                              )}
                              {canWrite && (
                                <ConfirmDelete
                                  what={`alert rule ${r.name}`}
                                  noun="rule"
                                  onConfirm={async () => {
                                    await api.deleteAlertRule(project, r.id);
                                    if (openRule === r.id) setOpenRule(null);
                                    setDone({ text: `Alert rule ${r.name} deleted.`, warnings: [] });
                                    q.reload();
                                  }}
                                >
                                  Nothing more is sent for it and its delivery history is removed. This cannot be undone.
                                </ConfirmDelete>
                              )}
                            </div>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </Panel>
            <RuleDeliveryEditor project={project} rule={rules.find((r) => r.id === timingRule) ?? null} onClose={() => setTimingRule(null)} onSaved={q.reload} />
            {testMsg && <p className={testMsg.ok ? 'toast' : 'form-error'} role={testMsg.ok ? 'status' : 'alert'}>{testMsg.text}</p>}
            {editing && (
              <EditRule
                key={editing.id}
                project={project}
                rule={editing}
                onClose={() => setEditRule(null)}
                onSaved={(text, value, warnings) => {
                  setEditRule(null);
                  setSecret(value ? { value, rule: editing.name } : null);
                  setDone({ text, warnings });
                  q.reload();
                }}
              />
            )}
            {shown && <Deliveries key={shown.id} project={project} rule={shown} onClose={closeDeliveries} />}
            <Notices warnings={q.data.warnings} truncated={q.data.truncated} title="About this list" />
            {canWrite
              ? (
                <RuleForm
                  project={project}
                  onCreated={(name, value, warnings) => {
                    setSecret(value ? { value, rule: name } : null);
                    // The "shown once" warning is carried by the secret panel itself.
                    setDone({ text: `Alert rule ${name} created.`, warnings: value ? [] : warnings });
                    q.reload();
                  }}
                />
              )
              : <p className="muted" style={{ fontSize: 12.5 }}>Your role is read-only: creating and deleting alert rules needs write access to this project.</p>}
          </>
        )}
    </>
  );
}
