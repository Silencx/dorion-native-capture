// Builds the shelter plugin folder (../shelter: plugin.js, plugin.json, dorion-capture.exe) from
// native-capture.js and the helper, which it builds first (needs Rust).
// Run: node plugin/build-shelter.mjs [owner/repo | exe url]
// With a repository (or url) given, the plugin downloads the exe from there when it is first
// added. The link to add in shelter is then
//   https://raw.githubusercontent.com/<owner>/<repo>/HEAD/shelter/
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const arg = process.argv[2] ?? '';
const isUrl = /^https?:\/\//.test(arg);
const repo = isUrl ? '' : arg;
if (repo && !/^[\w.-]+\/[\w.-]+$/.test(repo)) throw new Error('expected owner/repo or a url');
const url = isUrl ? arg : repo ? `https://raw.githubusercontent.com/${repo}/HEAD/shelter/dorion-capture.exe` : '';
// Build the helper here, so it always matches; personal folder names are kept out of the exe,
// and the C runtime is built in (not every PC has it).
const crate = path.join(dir, '..', 'dorion-capture');
const remap = [[path.join(dir, '..'), 'src'], [os.homedir(), 'home']].map(([from, to]) => `--remap-path-prefix=${from}=${to}`);
execFileSync('cargo', ['build', '--release', '--quiet'], {
  cwd: crate, stdio: 'inherit', env: { ...process.env, CARGO_ENCODED_RUSTFLAGS: ['-Ctarget-feature=+crt-static', ...remap].join('\x1f') },
});
const exeFile = fs.readFileSync(path.join(dir, '..', 'dorion-capture', 'target', 'release', 'dorion-capture.exe'));
const exe = url ? { url, sha256: crypto.createHash('sha256').update(exeFile).digest('hex') } : null;

const source = fs.readFileSync(path.join(dir, 'native-capture.js'), 'utf8').replaceAll('\r\n', '\n');
const startAt = source.indexOf('((host) => {');
const endAt = source.lastIndexOf('\n})({ shelter: false');
if (startAt < 0 || endAt < 0) throw new Error('native-capture.js does not look as expected');
const start = source.slice(startAt + 1, endAt) + '\n}';

// Shelter evaluates "return <this file>", so it must start with the expression itself.
const js = `(() => {
const start = ${start};
let running;
return {
  onLoad() { running = start({ shelter: true, store: shelter.plugin.store, exe: ${JSON.stringify(exe)} }); },
  onUnload() { running?.stop(); running = null; },
  settings: () => running?.settings(),
};
})()
`;
const manifest = {
  name: 'Native capture',
  author: repo ? repo.split('/')[0] : 'dorion-native-capture',
  description: 'Smooth game streaming in Dorion, with previews, quality choice and stream audio. Needs dorion-capture.exe (Windows).',
  hash: crypto.createHash('md5').update(js).digest('hex'), // shelter updates when this changes
};
const out = path.join(dir, '..', 'shelter');
fs.mkdirSync(out, { recursive: true });
fs.writeFileSync(path.join(out, 'plugin.js'), js);
fs.writeFileSync(path.join(out, 'dorion-capture.exe'), exeFile);
fs.writeFileSync(path.join(out, 'plugin.json'), JSON.stringify(manifest, null, 2) + '\n');
console.log('shelter plugin built', url || '(no download address yet)');