#!/usr/bin/env node
// Entry point of the native build steps the @getargus/expo config plugin installs (Xcode phase,
// Gradle task). Finds @getargus/build-tools from the app (it is a dev dependency next to the
// Metro integration) and runs `argus-build <command>`. Plain CommonJS, no build step.
//
// Policy (ARGUS_SYMBOL_UPLOAD): auto (default) warns and lets the build continue when symbols
// cannot be uploaded; required fails the build; off does nothing.
'use strict';
const path = require('node:path');

const args = process.argv.slice(2);
const env = process.env;
const policy = (env.ARGUS_SYMBOL_UPLOAD || 'auto').toLowerCase();
const inXcode = !!env.TARGET_BUILD_DIR;
// Xcode runs phases in ios/, Gradle tasks in the app directory (see argus.gradle).
const projectRoot = env.PROJECT_ROOT || (inXcode && env.PROJECT_DIR ? path.resolve(env.PROJECT_DIR, '..') : process.cwd());

let cli;
try {
  const pkg = require.resolve('@getargus/build-tools/package.json', { paths: [projectRoot, __dirname] });
  cli = require(path.join(path.dirname(pkg), 'dist', 'index.cjs'));
} catch (e) {
  const prefix = policy === 'required' ? (inXcode ? 'error: ' : '') : inXcode ? 'warning: ' : '';
  console.log(
    `${prefix}[argus] @getargus/build-tools is not installed in ${projectRoot}: this build's symbols are NOT uploaded ` +
      '(add it as a dev dependency: it also provides withArgus for metro.config).'
  );
  process.exit(policy === 'required' ? 1 : 0);
}

cli
  .runCli(args, {})
  .then((code) => process.exit(code))
  .catch((e) => {
    console.log(`${inXcode ? 'error: ' : ''}[argus] ${e && e.message ? e.message : String(e)}`);
    process.exit(policy === 'required' ? 1 : 0);
  });
