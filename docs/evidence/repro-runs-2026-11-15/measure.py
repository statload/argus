#!/usr/bin/env python3
"""Reproduction measurement: drive each case as a user, then generate + run its test with `argus repro run`.
usage: measure.py <cases.json> <out.json>   (env from <scratch>/x)"""
import json, os, subprocess, sys, time, urllib.request

ARGUS = os.environ['ARGUS']
URL = os.environ['ARGUS_URL']
ROOT = os.environ['ROOT']
KEYS = {p: json.load(open(f'<scratch>/{p}.json'))['admin_key'] for p in ('web', 'next')}
KEY = KEYS['web']


def get(path, project='web'):
    req = urllib.request.Request(URL + path, headers={'authorization': f'Bearer {KEYS[project]}'})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)


def main():
    cases = json.load(open(sys.argv[1]))
    out = []
    for c in cases:
        project = c.get('project', 'web')
        env = dict(os.environ, START=c.get('start', '/'), FLUSH=c.get('flush', '#flush'))
        d = subprocess.run(['node', '<scratch>/drive.mjs', c['base'], c['flow']], capture_output=True, text=True, env=env, timeout=300)
        try:
            driven = json.loads(d.stdout.strip().splitlines()[-1])
        except Exception:
            out.append({**c, 'status': 'driver_failed', 'detail': (d.stderr or d.stdout)[-500:]})
            continue
        sid = driven['session']
        issue = None
        for _ in range(40):
            time.sleep(0.5)
            issues = get(f'/api/v1/projects/{project}/issues?limit=50', project)['data']
            match = [i for i in issues if c['issue'] in i['title']]
            if match:
                issue = match[0]
                try:
                    rec = get(f"/api/v1/projects/{project}/issues/{issue['short_id']}/repro?session={sid}", project)['data']
                    if rec.get('source', {}).get('session_id') == sid:
                        break
                except Exception:
                    pass
        if not issue:
            out.append({**c, 'session': sid, 'status': 'no_issue', 'page_errors': driven['page_errors']})
            continue
        run_dir = f"<scratch>/runs/{c['id']}"
        cmd = [ARGUS, 'repro', 'run', str(issue['short_id']), '--api-key', KEYS[project], '--project', project, '--session', sid, '--base-url', c.get('run_base', c['base']),
               '--project-dir', f'{ROOT}/examples/next-matrix', '--out', run_dir]
        if c.get('verify_fix'):
            cmd += ['--verify-fix']
        if c.get('config'):
            cmd += ['--config', c['config']]
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=400)
        if r.returncode == 2 and 'generated no browser test' in r.stderr:
            out.append({**c, 'session': sid, 'issue_short_id': issue['short_id'], 'status': 'not_generated', 'why': r.stderr.strip()[-300:]})
            print(c['id'], 'not_generated', r.stderr.strip()[-200:], flush=True)
            continue
        lines = r.stdout.splitlines()
        status = next((l.split(': ', 1)[1] for l in lines if l.startswith('status: ')), 'run_failed')
        run_id = next((l.split(': ', 1)[1] for l in lines if l.startswith('run: ')), None)
        detail = {}
        if run_id:
            runs = get(f"/api/v1/projects/{project}/issues/{issue['short_id']}/repro/runs", project)['data']['runs']
            run = next((x for x in runs if x['id'] == run_id), {})
            detail = {'why': run.get('evidence', {}).get('verdict', {}).get('why'), 'reason': run.get('evidence', {}).get('verdict', {}).get('reason'),
                      'path': run.get('evidence', {}).get('path'), 'blocked': run.get('outcome', {}).get('blocked'),
                      'observed': [(o.get('error_type'), o.get('issue_short_id')) for o in run.get('evidence', {}).get('observed', [])]}
        try:
            manifest = json.load(open(f"{run_dir}/argus-repro-{issue['short_id']}.manifest.json"))
            detail['interactions'] = manifest.get('interactions_recorded')
            detail['steps'] = [(s['n'], s['op'], s['source']) for s in manifest.get('steps', [])]
        except Exception:
            pass
        out.append({**c, 'session': sid, 'issue_short_id': issue['short_id'], 'status': status, 'exit': r.returncode, **detail,
                    'stderr': r.stderr[-400:] if r.returncode == 2 else None})
        print(c['id'], status, detail.get('why'), flush=True)
    json.dump(out, open(sys.argv[2], 'w'), indent=1)


main()
