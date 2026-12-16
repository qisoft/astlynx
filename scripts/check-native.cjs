// Refuse incomplete or mislabelled native packages before npm pack.
const fs = require('node:fs');
const { execFileSync } = require('node:child_process');
const { version, os, cpu } = require('../package.json');

for (const system of os) {
  for (const arch of cpu) {
    const file = 'native/' + system + '-' + arch + '/astlynx';
    fs.accessSync(file, fs.constants.X_OK);
    const header = Buffer.alloc(20);
    const fd = fs.openSync(file, 'r');
    fs.readSync(fd, header);
    fs.closeSync(fd);
    const valid = system === 'linux'
      ? header.readUInt32BE() === 0x7f454c46 && header.readUInt16LE(18) === (arch === 'x64' ? 62 : 183)
      : header.readUInt32LE() === 0xfeedfacf && header.readUInt32LE(4) === (arch === 'x64' ? 0x01000007 : 0x0100000c);
    if (!valid) throw Error('Unexpected format or architecture in ' + file);
  }
}
const actual = execFileSync(process.execPath, ['bin/astlynx.cjs', '--version'], {encoding: 'utf8'});
if (actual.trim() !== 'astlynx ' + version) throw Error('CLI version mismatch');
