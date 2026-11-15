# Publishing the SDKs (owner's checklist)

Everything except these steps is automated and was rehearsed against a local registry. Background:
[README.md](README.md).

## 0. Before you start

* The commit you tag must be on `main` and contain the cut of the version (`docs/releases/releases.json` lists
  it; CI is green on it). For 0.8.1 that is the cut commit `c6eb522` or any later `main` commit whose SDK
  sources are unchanged (check it: `node scripts/sdk-release/release.mjs verify-tag sdk-v0.8.1-rc.1` prints
  "publishes 0.8.1-rc.1 from the 0.8.1 cut"). 0.8.0 is published (final, `latest`, 2026-11-15): never tag
  `sdk-v0.8.0*` again. 0.7.0 exists only as the release candidate `0.7.0-rc.1` and 0.6.0 only as `0.6.0-rc.2`;
  both were superseded by 0.8.0: never tag `sdk-v0.7.0`, `sdk-v0.6.0` or another `sdk-v0.7.0-rc.*` /
  `sdk-v0.6.0-rc.*`. 0.5.0 was cut but never published: never tag `sdk-v0.5.0*`. On any commit from the 0.8.1 cut
  on, the workflow refuses all of them (the packages are at 0.8.1); on an older commit it would not, so this is a
  rule for you, not only for the tooling.
* Step 1 is done for the six packages: every candidate since `sdk-v0.6.0-rc.2` and the final 0.8.0 published
  through them. **The entries do not allow `npm dist-tag`**: the promotion of 0.8.0 (step 3) stopped at its first
  package with `This trusted publisher cannot manage dist-tags` (run `43681199627`, 2026-11-15), and `latest` was
  moved by hand. Tick **npm dist-tag** on each package's settings page before step 3 (step 1, "Allowed actions"),
  or plan to move `latest` by hand again (see step 3). Do step 1 again only for a new package, and only when you
  can push the tag within two days: npm lets a new trusted-publisher entry expire if no publish uses it within 2
  days.

## 1. On npmjs.com, once per package (six times)

For each of `@getargus/core`, `@getargus/browser`, `@getargus/node`, `@getargus/react-native`, `@getargus/expo`,
`@getargus/build-tools`:

1. Open `https://www.npmjs.com/package/<name>` → **Settings**.
2. Under **Trusted Publisher**, choose **GitHub Actions** and fill in:
   * **Organization or user:** `Saati-Ne-Kadar`
   * **Repository:** `argus`
   * **Workflow filename:** `publish.yml` (only the file name)
   * **Environment name:** leave empty
   * **Allowed actions:** tick **`npm publish`** and **`npm dist-tag`**. (New entries allow only
     `npm stage publish` by default; without `npm publish` the workflow cannot publish, without `npm dist-tag`
     it cannot move `latest`: the six entries have `npm publish` only, as the 0.8.0 promotion showed.)
3. **Save** (npm does not check the entry when you save; a typo shows up as a failed publish of that package).

## 2. Release candidate

```
git fetch origin && git tag sdk-v0.8.1-rc.1 origin/main && git push origin sdk-v0.8.1-rc.1
```

What you will see, in GitHub → Actions → **publish-sdk** (10 to 25 minutes):

* job `mobile-core` builds the Rust core (macOS); job `publish` checks that the tag names the 0.8.1 cut, packs,
  checks the tarballs, rehearses the whole publish on a local registry, then publishes the six packages under the
  dist-tag `next` and installs them from npm into clean projects;
* the run's **Summary** shows: tarball sizes, the rehearsal, a table "Publish of 0.8.1-rc.1 (tag next)
  complete" with one row per package, the clean-project results against npm, and "Registry state of
  0.8.1-rc.1";
* on npm: `npm view @getargus/core dist-tags` shows `next: '0.8.1-rc.1'` (it said `0.8.0` before); `latest`
  is unchanged (0.8.0 for all six). Nobody gets the candidate without asking for it.

To try it in an app before promoting: `npm install @getargus/react-native@0.8.1-rc.1 @getargus/expo@0.8.1-rc.1`.

## 3. Promote to stable

When you are happy with the candidate, tag the **same commit**:

```
git tag sdk-v0.8.1 sdk-v0.8.1-rc.1^{} && git push origin sdk-v0.8.1
```

The workflow publishes 0.8.1 under `next` only after proving each tarball is, version strings aside, the
candidate that was tested; installs 0.8.1 from npm into clean projects; then moves `latest` to 0.8.1 for all six.
Afterwards `npm view @getargus/<name> version` prints `0.8.1` for every package.

This path ran against npm once, for 0.8.0 (`sdk-v0.8.0-rc.1` run `43668394872`, then `sdk-v0.8.0` run
`43681199627`, 2026-11-15): the candidate proof, the publish of 0.8.0 under `next` and the clean-project installs
from npm passed; the last step, the promotion, stopped at `@getargus/core` with `403 … This trusted publisher
cannot manage dist-tags` and changed nothing, so the run is red. `latest` was then moved by hand for each of the six
(`npm dist-tag add @getargus/<name>@0.8.0 latest`, with the owner's npm login and 2FA); `npm view` shows `latest`
and `next` at 0.8.0 for all six. **Known state: until "npm dist-tag" is allowed on the six entries, the final run
publishes and tests 0.8.1 and then stops at the promotion; move `latest` by hand the same way:**

```
for p in core browser node react-native expo build-tools; do npm dist-tag add @getargus/$p@0.8.1 latest; done
```

With **npm dist-tag** ticked on all six entries, the workflow moves `latest` itself, the run ends green, and no
npm login or 2FA prompt is needed for a release. Either way nothing else differs: the version on npm and its
content are what the run published and tested. (A run that stopped at the promotion can also be finished by
**Re-run failed jobs** once the entries allow it; packages already on `latest` are skipped.)

Release notes (for a GitHub release or an announcement): `node scripts/sdk-release/release.mjs notes 0.8.1` —
0.8.1 is a patch release on top of 0.8.0, and its section is the whole difference.

## If a run fails

Open the run's Summary: the table says, per package, *published by this run*, *already on the registry*,
*FAILED* (with npm's message) or *not attempted*. Fix the cause and press **Re-run failed jobs** on the same run;
packages already on npm are verified and skipped, nothing is published twice. Do not delete or move the tag.

| Message | Cause | Fix |
|---|---|---|
| `npm publish failed: … 404` / `ENEEDAUTH` / `E403` for one package | its trusted-publisher entry is missing, mistyped, or lacks **npm publish** | correct the entry (step 1), re-run |
| promotion stops with `This trusted publisher cannot manage dist-tags` (or another `dist-tag` error) | **npm dist-tag** not ticked (the case of 0.8.0) | tick it and re-run, or by hand: `npm dist-tag add @getargus/<name>@0.8.1 latest` for the remaining rows |
| `… already on the registry with other content` | that version was published before from another build | nothing can replace it: cut the next version |
| `no release candidate 0.8.1-rc.N` / `content differs from …-rc.N` | the final tag is not on the candidate's commit | tag the candidate's commit |
| `sources differ from the 0.8.1 cut` | SDK code changed on `main` after the cut | tag the cut commit, or cut a new version |

## Afterwards

* Optional, recommended: on each package, **Settings → Publishing access → Require two-factor authentication and
  disallow tokens**. Trusted publishing keeps working.
* Update the npm column of `docs/VERIFICATION.md` "Packages" and check it: `python3 scripts/doc_facts_check.py --npm`.
