// Serves the plugin test page on http://127.0.0.1:5799 (index.html + ../native-capture.js).
// With TEST_PORT set, the plugin is served pointing at a test helper on that port
// (start that helper with DORION_CAPTURE_TEST_PORT=<same port>), so Dorion's helper is left alone.
// With TEST_EXE also set, the plugin's dorion-capture: link is replaced by /open-link, which starts
// that exe (as Windows would), without registering anything.
import http from 'node:http';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const testPort = process.env.TEST_PORT;
const testExe = process.env.TEST_EXE;
const files = {
  '/': [path.join(dir, 'index.html'), 'text/html'],
  // /shelter: the same page with the shelter build, loaded the way shelter does it.
  '/shelter': [path.join(dir, 'index.html'), 'text/html'],
  '/dorion-capture.exe': [path.join(dir, '..', '..', 'shelter', 'dorion-capture.exe'), 'application/octet-stream'],
  '/shelter-plugin.js': [path.join(dir, '..', '..', 'shelter', 'plugin.js'), 'text/javascript'],
  '/native-capture.js': [path.join(dir, '..', 'native-capture.js'), 'text/javascript'],
};
http.createServer((req, res) => {
  if (testExe && req.url === '/open-link') {
    const child = spawn(testExe, ['--background'], { env: { ...process.env, DORION_CAPTURE_TEST_PORT: testPort, DORION_CAPTURE_TEST_ORIGIN: 'http://127.0.0.1:5799' } });
    console.log('link opened, helper', child.pid);
    res.writeHead(204); return res.end();
  }
  const f = files[req.url];
  if (!f) { res.writeHead(404); return res.end(); }
  res.writeHead(200, { 'content-type': f[1], 'cache-control': 'no-store' });
  if (req.url.endsWith('.exe')) return res.end(fs.readFileSync(f[0]));
  let body = fs.readFileSync(f[0], 'utf8');
  if (req.url === '/shelter') body = body.replace(/<script src="[^"]*native-capture\.js"><\/script>/, `<script>
    (async () => {
      const js = await (await fetch('/shelter-plugin.js')).text();
      window.__store = JSON.parse(localStorage.getItem('store') ?? '{}');
      window.__plugin = (0, eval)('shelter=>{return ' + js + '\\n}')({ plugin: { store: window.__store } });
      window.__plugin.onLoad();
    })();
  </script>`);
  const isPlugin = req.url.endsWith('.js');
  if (testPort && isPlugin) body = body.replace('ws://127.0.0.1:47823', `ws://127.0.0.1:${testPort}`);
  if (testExe && isPlugin) body = body.replace('dorion-capture://start', '/open-link');
  res.end(body);
}).listen(5799, '127.0.0.1', () => console.log('http://127.0.0.1:5799', testPort ? `(helper on ${testPort})` : ''));
