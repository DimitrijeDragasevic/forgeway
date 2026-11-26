// Local server for the pages, inside the VM. No outside network. Every answer is a fixed file.
const http = require('http'), fs = require('fs'), path = require('path');
const ROOT = __dirname, PORT = +process.env.PORT || 8765;

http.createServer((req, res) => {
  const u = new URL(req.url, 'http://x');
  // Chromium may ask for a favicon on its own; an empty answer keeps a 404 out of the page's console
  if (u.pathname === '/favicon.ico') { res.writeHead(204, { 'cache-control': 'no-store' }); return res.end(); }
  const f = path.join(ROOT, path.normalize(u.pathname));
  if (!f.startsWith(ROOT + path.sep) || !f.endsWith('.html') || !fs.existsSync(f)) { res.writeHead(404); return res.end('nf'); }
  res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
  fs.createReadStream(f).pipe(res);
}).listen(PORT, '127.0.0.1', () => console.log('listening', PORT));
