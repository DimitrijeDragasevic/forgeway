// Local server for every page, font and API used by the measurement. No outside network.
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = __dirname, PORT = +process.env.PORT || 8765;
const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.css': 'text/css',
  '.woff2': 'font/woff2', '.png': 'image/png', '.json': 'application/json' };
const sleep = ms => new Promise(r => setTimeout(r, ms));
let favicons = 0;

http.createServer(async (req, res) => {
  const u = new URL(req.url, 'http://x');
  // API answers: random delay (up to 120 ms) and a server-side random nonce, so order and body vary per request.
  if (u.pathname === '/api/slow' || u.pathname === '/api/detail') {
    await sleep(Math.random() * (u.pathname === '/api/slow' ? 120 : 60));
    res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
    return res.end(JSON.stringify({ id: +u.searchParams.get('id'), nonce: Math.floor(Math.random() * 1e6) }));
  }
  // Chromium asks for a favicon on its own; an empty answer keeps a 404 out of the console. The count is read by
  // harness/controls.js to show whether this request reaches the server in a replay mode.
  if (u.pathname === '/favicon.ico') { favicons++; res.writeHead(204, { 'cache-control': 'no-store' }); return res.end(); }
  if (u.pathname === '/__favicons') { res.writeHead(200, { 'content-type': 'text/plain' }); return res.end(String(favicons)); }
  let p = u.pathname === '/' ? '/index.html' : u.pathname;
  if (p.endsWith('/')) p += 'index.html';
  if (p.startsWith('/app/')) p = '/vendor/todomvc/' + p.slice(5);
  else if (p === '/font/inter-400.woff2') p = '/vendor/inter-400.woff2';
  const f = path.join(ROOT, path.normalize(p));
  if (!f.startsWith(ROOT) || !fs.existsSync(f) || fs.statSync(f).isDirectory()) { res.writeHead(404); return res.end('nf'); }
  res.writeHead(200, { 'content-type': TYPES[path.extname(f)] || 'application/octet-stream', 'cache-control': 'no-store' });
  fs.createReadStream(f).pipe(res);
}).listen(PORT, '127.0.0.1', () => console.log('listening', PORT));
