import { useMemo, useState } from 'react';
import type { Derived, DerivedException, DerivedFrame, RawException, SymbolicationStatus } from '../api/types';
import {
  FRAME_STATUS_HELP, FRAME_STATUS_LABEL, derivedLocation, differsFromRaw, formatLocation, groupFrames, isRawLocation, rawLocation, shortSha, summarizeStack,
  type IndexedFrame, type StackSummary,
} from '../lib/frames';
import { Badge, useToggleSet } from './ui';

/** The banner that says how far the stack below can be trusted. Always rendered with a stack. */
export function TrustBanner({ summary, waitingOn }: { summary: StackSummary; waitingOn?: string[] }) {
  return (
    <div className="trust" data-trust={summary.trust} role="note" aria-label="Symbolication state of this stack">
      <div className="strip" aria-hidden="true" />
      <div className="trust-body">
        <strong>{summary.label}</strong>
        <p>
          {summary.explanation}
          {waitingOn && waitingOn.length > 0 && <> Waiting on: <span className="mono">{waitingOn.join(', ')}</span>.</>}
        </p>
      </div>
    </div>
  );
}

function SourceContextBlock({ frame }: { frame: DerivedFrame }) {
  const ctx = frame.context;
  if (!ctx) return null;
  const line = frame.line ?? ctx.pre.length + 1;
  const first = line - ctx.pre.length;
  const rows = [...ctx.pre.map((text) => ({ text, hit: false })), { text: ctx.line, hit: true }, ...ctx.post.map((text) => ({ text, hit: false }))];
  return (
    <div className="code" role="group" aria-label={`Source around line ${line}`}>
      <ol>
        {rows.map((row, i) => (
          <li key={i} className={row.hit ? 'hit' : undefined}>
            <span>{first + i}</span>
            <span>{row.text === '' ? ' ' : row.text}</span>
          </li>
        ))}
      </ol>
    </div>
  );
}

function FrameRow({ item, rawMode, open, onToggle, id }: { item: IndexedFrame; rawMode: boolean; open: boolean; onToggle: () => void; id: string }) {
  const { frame } = item;
  const rawLoc = isRawLocation(frame);
  const loc = rawMode ? rawLocation(frame.raw) : derivedLocation(frame);
  const showsRaw = rawMode || rawLoc;
  const cls = ['frame', frame.in_app ? 'app' : 'lib', showsRaw && frame.status !== 'not_applicable' ? 'rawloc' : ''].filter(Boolean).join(' ');
  const statusTone = frame.status === 'symbolicated' ? 'good' : frame.status === 'not_applicable' ? 'neutral' : 'hatched';
  const generated = rawLocation(frame.raw);
  return (
    <li>
      <div className={cls}>
        <div className="gutter" aria-hidden="true" />
        <div style={{ minWidth: 0 }}>
          <button type="button" className="frame-row" aria-expanded={open} aria-controls={id} onClick={onToggle}>
            <span className="caret" aria-hidden="true" />
            <span className="frame-fn">{loc.fn || <span className="muted">no symbol</span>}</span>
            <span className="frame-loc">{formatLocation(loc)}</span>
            <span className="frame-tags">
              {frame.inlined && !rawMode && <Badge tone="outline" plain title="Synthesized from inlining information; shares its raw frame with the caller below.">inlined</Badge>}
              <Badge tone="outline" plain>{frame.in_app ? 'in app' : 'library'}</Badge>
              {rawMode
                ? <Badge tone="hatched" title="As sent by the device, before symbolication.">raw frame</Badge>
                : <Badge tone={statusTone} title={FRAME_STATUS_HELP[frame.status]}>{FRAME_STATUS_LABEL[frame.status]}</Badge>}
            </span>
          </button>
          {open && (
            <div className="frame-detail" id={id}>
              {rawLoc && !rawMode && <p className="dim" style={{ fontSize: 13 }}>{FRAME_STATUS_HELP[frame.status]}</p>}
              {!rawMode && <SourceContextBlock frame={frame} />}
              <dl className="kv" style={{ fontSize: 12.5 }}>
                {!rawMode && differsFromRaw(frame) && (
                  <>
                    <dt>Raw frame</dt>
                    <dd className="mono">{[generated.fn, formatLocation(generated)].filter(Boolean).join(' at ') || '–'}</dd>
                  </>
                )}
                {frame.artifact && (<><dt>Resolved by</dt><dd className="mono" title={frame.artifact}>artifact {shortSha(frame.artifact)}</dd></>)}
                {frame.raw?.debug_id && (<><dt>Debug id</dt><dd className="mono">{frame.raw.debug_id}</dd></>)}
                {frame.raw?.instruction_addr && (<><dt>Instruction</dt><dd className="mono">{frame.raw.instruction_addr}{frame.raw.image_addr ? ` (image ${frame.raw.image_addr})` : ''}</dd></>)}
                {frame.raw?.image_uuid && (<><dt>Image</dt><dd className="mono">{frame.raw.package ? `${frame.raw.package} ` : ''}{frame.raw.image_uuid}</dd></>)}
                {!frame.context && !rawMode && frame.status === 'symbolicated' && (<><dt>Source</dt><dd className="muted">No source snippet stored for this frame.</dd></>)}
              </dl>
            </div>
          )}
        </div>
      </div>
    </li>
  );
}

function ExceptionBlock({ exception, index, rawMode, expandAll, prefix }: { exception: DerivedException; index: number; rawMode: boolean; expandAll: boolean; prefix: string }) {
  const frames = useMemo(
    // Inlined frames are synthesized by the symbolicator; the device never sent them.
    () => (rawMode ? exception.frames.filter((f) => !f.inlined) : exception.frames),
    [exception.frames, rawMode],
  );
  const items = useMemo(() => groupFrames(frames), [frames]);
  const firstContext = frames.findIndex((f) => f.in_app && f.context);
  const [openFrames, toggleFrame] = useToggleSet(firstContext >= 0 && index === 0 ? [String(firstContext)] : []);
  const [openRuns, toggleRun] = useToggleSet();

  return (
    <section className="panel" aria-label={index === 0 ? 'Exception' : `Cause ${index}`}>
      <div className="exc-head">
        {index > 0 && <div className="cause">Caused by</div>}
        <div className="type">{exception.type ?? 'Error'}</div>
        {exception.message && <div className="msg">{exception.message}</div>}
      </div>
      {frames.length === 0 ? (
        <p className="muted" style={{ padding: '0 14px 12px' }}>No stack frames were captured for this exception.</p>
      ) : (
        <ol className="frames" aria-label="Stack frames, most recent call first">
          {items.map((item) => {
            if (item.kind === 'frame') {
              const key = String(item.index);
              return <FrameRow key={key} item={item} rawMode={rawMode} open={openFrames.has(key)} onToggle={() => toggleFrame(key)} id={`${prefix}-f${key}`} />;
            }
            const open = expandAll || openRuns.has(item.key);
            return (
              <li key={item.key}>
                <button type="button" className="fold" aria-expanded={open} onClick={() => toggleRun(item.key)} disabled={expandAll}>
                  <span className="caret" aria-hidden="true" />
                  {open ? `Hide ${item.frames.length} library or system frames` : item.label}
                </button>
                {open && (
                  <ol className="frames">
                    {item.frames.map((f) => {
                      const key = String(f.index);
                      return <FrameRow key={key} item={f} rawMode={rawMode} open={openFrames.has(key)} onToggle={() => toggleFrame(key)} id={`${prefix}-f${key}`} />;
                    })}
                  </ol>
                )}
              </li>
            );
          })}
        </ol>
      )}
    </section>
  );
}

/**
 * Exception chain with stack frames. The trust banner and per-frame labels make sure a raw
 * (minified / obfuscated / address-only) frame can never be mistaken for a source line.
 */
export function StackTrace({ derived, status, rawException, idPrefix = 'st' }: { derived: Derived | null; status: SymbolicationStatus; rawException?: RawException; idPrefix?: string }) {
  const [rawMode, setRawMode] = useState(false);
  const [expandAll, setExpandAll] = useState(false);

  // Before processing there is no derived model: show what the device sent, flagged as raw.
  const exceptions: DerivedException[] = useMemo(() => {
    if (derived && derived.exceptions.length > 0) return derived.exceptions;
    return (rawException?.values ?? []).map((v) => ({
      type: v.type,
      message: v.message,
      frames: (v.stack?.frames ?? []).map((raw) => ({
        function: raw.function, module: raw.module, file: raw.file, line: raw.line, column: raw.column,
        in_app: raw.in_app === true, status: v.stack?.premapped ? 'not_applicable' : 'missing_artifact', raw,
      } satisfies DerivedFrame)),
    }));
  }, [derived, rawException]);

  const effectiveStatus: SymbolicationStatus = derived ? status : status === 'symbolicated' ? 'pending' : status;
  const summary = summarizeStack(effectiveStatus, exceptions);
  const hasFolds = exceptions.some((e) => groupFrames(e.frames).some((i) => i.kind === 'collapsed'));
  const hasFrames = summary.total > 0;

  if (exceptions.length === 0) {
    return (
      <div className="stack-gap">
        <TrustBanner summary={summary} waitingOn={derived?.waiting_on} />
        <div className="panel state-panel">
          <h2>No stack trace</h2>
          <p>{status === 'pending' ? 'The event has not been processed yet.' : 'This event carries no exception frames. The raw report, if any, is in the payload below.'}</p>
        </div>
      </div>
    );
  }

  return (
    <div className="stack-gap">
      <TrustBanner summary={summary} waitingOn={derived?.waiting_on} />
      {hasFrames && (
        <div className="actions" role="group" aria-label="Stack display">
          <button type="button" className="btn" aria-pressed={rawMode} onClick={() => setRawMode((v) => !v)}>Raw frames</button>
          {hasFolds && <button type="button" className="btn" aria-pressed={expandAll} onClick={() => setExpandAll((v) => !v)}>All frames</button>}
          <span className="muted" style={{ fontSize: 12.5 }}>
            {rawMode
              ? 'Showing frames exactly as the device sent them.'
              : `${summary.total} frames, ${summary.inApp} in app${summary.unresolved > 0 ? `, ${summary.unresolved} raw` : ''}. Most recent call first.`}
          </span>
        </div>
      )}
      {exceptions.map((exception, i) => (
        <ExceptionBlock key={`${i}-${rawMode ? 'r' : 'd'}`} exception={exception} index={i} rawMode={rawMode} expandAll={expandAll} prefix={`${idPrefix}-e${i}`} />
      ))}
    </div>
  );
}
