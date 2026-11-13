/** The human-readable discovery report (`argus-build discover` without --json). */
import type { AppReport, DiscoveryReport, EntryPoint } from './discover';

const MARK: Record<EntryPoint['connected'], string> = { yes: 'connected    ', no: 'NOT connected', undetermined: 'undetermined ' };

function app(a: AppReport): string[] {
  const out: string[] = [];
  out.push(`${a.path}  (${a.name}) — ${a.kind}${a.roles.length ? ` [${a.roles.join(', ')}]` : ''}, ${a.language}, ${a.moduleSystem}`);
  if (a.versions.length) {
    out.push('  versions');
    for (const v of a.versions) {
      const sup = v.support ? `${v.support.class}${v.support.row ? ` — matrix: ${v.support.row} (${v.support.status})` : ` — ${v.support.status}`}` : 'not in the support matrix';
      out.push(`    ${v.package.padEnd(14)} ${(v.installed ?? (v.source.startsWith('declared') ? 'not installed' : 'could not determine')).padEnd(10)} declared ${v.declared}  ${sup}`);
    }
  }
  const b = a.build;
  if (b.next) out.push(`  build    next.config: ${b.next.file ?? 'none'}${b.next.shape ? ` (${b.next.module}, exports ${b.next.shape}${b.next.wrappers.length ? ` via ${b.next.wrappers.join('(')}(…)` : ''})` : ''}; router ${b.next.router}; build bundler ${b.next.bundler}${b.next.output ? `; output ${b.next.output}` : ''}${b.next.argusWrapped ? '; withArgus ✓' : ''}`);
  if (b.metro) out.push(`  build    metro.config: ${b.metro.file ?? 'none (Expo default)'}${b.metro.shape ? ` (exports ${b.metro.shape}${b.metro.wrappers.length ? ` via ${b.metro.wrappers.join('(')}(…)` : ''})` : ''}${b.metro.argusWrapped ? '; withArgus ✓' : ''}`);
  if (b.expo) out.push(`  build    Expo config: ${b.expo.appJson ? 'app.json' : 'no app.json'}${b.expo.dynamicFile ? ` + ${b.expo.dynamicFile} (${b.expo.dynamicShape})` : ''}; plugins: ${b.expo.plugins ? b.expo.plugins.join(', ') || 'none' : 'could not determine'}`);
  if (b.node) out.push(`  build    runs with ${b.node.runners.join(', ') || 'could not determine'}; --enable-source-maps: ${b.node.sourceMaps}`);
  out.push('  entry points');
  for (const e of a.entryPoints) {
    out.push(`    ${MARK[e.connected]}  ${e.id}${e.role === 'script' ? ' (script)' : ''}${e.order === 'later' ? ' — init loads late' : ''}`);
    out.push(`                   ${e.reason}${e.via.length && e.kind === 'process' ? ` [${e.via.join(', ')}]` : ''}`);
  }
  const g = a.argus;
  out.push('  argus');
  out.push(`    packages        ${g.packages.length ? g.packages.map((p) => `${p.name}@${p.installed ?? p.declared}`).join(', ') : 'none'}`);
  out.push(`    init calls      ${g.initCount}${g.initSites.map((s) => `\n                    ${s.file}:${s.line} ${s.fn}() from ${s.module} — ${s.placement}; dsn ${s.dsn}; release ${s.release}`).join('')}`);
  out.push(`    artifact upload ${g.artifactUpload.state} — ${g.artifactUpload.detail}${g.artifactUpload.evidence.length ? ` (${g.artifactUpload.evidence.join(', ')})` : ''}`);
  out.push(`    build identity  ${g.buildIdentity.state} — ${g.buildIdentity.detail}`);
  out.push(`    DSN             ${g.dsn.mode} — ${g.dsn.detail}`);
  out.push(`    client secrets  ${g.secretsInClient.length ? g.secretsInClient.map((s) => `${s.name} at ${s.where}`).join('; ') : 'none found'}`);
  if (a.otherSdks.length) out.push(`    other SDKs      ${a.otherSdks.join(', ')}`);
  if (a.trpc) {
    const c = a.trpc.procedureCount;
    out.push(`  tRPC     ${a.trpc.procedures.length} procedures (${c.query} queries, ${c.mutation} mutations${c.subscription ? `, ${c.subscription} subscriptions` : ''}) under ${a.trpc.roots.map((r) => `${r.name} (${r.file}:${r.line}${r.inferred ? ', inferred' : ''})`).join(', ') || 'no root found'}`);
    for (const ad of a.trpc.adapters) out.push(`           adapter ${ad.fn} at ${ad.file}:${ad.line}, onError: ${ad.onError}`);
    if (a.trpc.argusMiddleware.length) out.push(`           createTrpcMiddleware at ${a.trpc.argusMiddleware.map((m) => `${m.file}:${m.line}`).join(', ')}`);
    if (a.trpc.undetermined.length) out.push(`           ${a.trpc.undetermined.length} router entr(ies) could not be followed (see --json)`);
  }
  if (a.bullmq) {
    const q = a.bullmq;
    const named = (list: { name: string | undefined }[]): string => `${list.length}${list.some((x) => !x.name) ? ` (${list.filter((x) => !x.name).length} with a name that could not be determined)` : ''}`;
    out.push(`  BullMQ   queues ${named(q.queues)}, workers ${named(q.workers)}, schedulers / repeatable jobs ${q.schedulers.length}${q.factories.length ? `; worker factories: ${q.factories.map((f) => `${f.name} (${f.file}${f.instrumented ? ', instrumented' : ''})`).join(', ')}` : ''}`);
    const instrumented = q.workers.filter((w) => w.instrumentWorker || w.wrapProcessor).length;
    out.push(`           workers reporting to Argus: ${instrumented} of ${q.workers.length}`);
  }
  if (a.gaps.length) {
    out.push('  gaps');
    for (const gp of a.gaps) out.push(`    [${gp.severity}] ${gp.message}\n           fix: ${gp.fix}`);
  }
  if (a.flowSuggestions.length) {
    out.push('  flow suggestions (GUESSES from procedure names — nothing is instrumented unless you choose it with --flow)');
    for (const f of a.flowSuggestions) out.push(`    ${f.procedure}  (${f.file}:${f.line}) — ${f.reason}`);
  }
  if (a.undetermined.length) {
    out.push('  could not determine');
    for (const u of a.undetermined.slice(0, 12)) out.push(`    ${u.what}: ${u.why}`);
    if (a.undetermined.length > 12) out.push(`    … ${a.undetermined.length - 12} more (see --json)`);
  }
  return out;
}

export function renderDiscovery(r: DiscoveryReport): string {
  const out = [`Argus discovery — ${r.root}`, ''];
  out.push(...r.summary, '');
  out.push(`workspace: ${r.workspace.kind}${r.workspace.packageManager ? `, ${r.workspace.packageManager.name}${r.workspace.packageManager.version ? `@${r.workspace.packageManager.version}` : ''} (${r.workspace.packageManager.source})` : ', package manager could not be determined'}`);
  for (const p of r.workspace.problems) out.push(`  problem: ${p}`);
  if (r.libraries.length) out.push(`libraries (not analysed as apps): ${r.libraries.join(', ')}`);
  out.push('');
  for (const a of r.apps) out.push(...app(a), '');
  out.push('Support classes are the definitions of docs/VERIFICATION.md (supported / expected-unverified / unsupported).');
  return out.join('\n');
}
