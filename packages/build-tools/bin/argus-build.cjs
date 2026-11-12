#!/usr/bin/env node
'use strict';
// Thin launcher kept outside dist/ so the bin link exists before the package is built.
require('../dist/cli.cjs')
  .main(process.argv.slice(2))
  .then((code) => {
    process.exitCode = code;
  });
