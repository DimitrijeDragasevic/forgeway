import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const uiRoot = path.resolve(__dirname, '..');
const distDir = path.join(uiRoot, 'dist');
const outDir = path.join(uiRoot, 'dist-mcp');
const assetsDir = path.join(distDir, 'assets');

const assetFiles = fs.readdirSync(assetsDir).sort();
const cssContent = assetFiles
  .filter((f) => f.endsWith('.css'))
  .map((f) => fs.readFileSync(path.join(assetsDir, f), 'utf8'))
  .join('\n');

const jsContent = assetFiles
  .filter((f) => f.endsWith('.js'))
  .map((f) => fs.readFileSync(path.join(assetsDir, f), 'utf8'))
  .join('\n;\n')
  // Prevent accidental premature closing of inline <script> tags
  .replace(/<\/script>/gi, '<\\/script>');

if (!jsContent || !cssContent) {
  throw new Error('Missing compiled JS or CSS assets in ui/dist/assets');
}

const html = `<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <meta name="makefast-surface" content="mcp-app" />
    <meta name="theme-color" content="#050506" />
    <title>Makefast</title>
    <style>${cssContent}</style>
  </head>
  <body>
    <div id="root"></div>
    <script type="module">${jsContent}</script>
  </body>
</html>
`;

fs.mkdirSync(outDir, { recursive: true });
const outPath = path.join(outDir, 'mcp-app.html');
fs.writeFileSync(outPath, html, 'utf8');
const sizeKb = (Buffer.byteLength(html, 'utf8') / 1024).toFixed(1);
console.log(`Built single-file MCP App bundle: ${outPath} (${sizeKb} KiB)`);
