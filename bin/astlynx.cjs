#!/usr/bin/env node
const path = require('node:path');
const platform = process.platform + '-' + process.arch;
const cli = path.join(__dirname, '..', 'native', platform, 'astlynx');

if (!process.execve) {
  console.error('Astlynx requires Node.js 24 or newer.');
  process.exit(1);
}
if (!require('node:fs').existsSync(cli)) {
  console.error('No Astlynx executable for ' + platform);
  process.exit(1);
}
process.execve(cli, [cli, ...process.argv.slice(2)], process.env);
