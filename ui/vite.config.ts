import { defineConfig, type Plugin } from 'vite';
import react from '@vitejs/plugin-react';

function airGapBundleSanitizer(): Plugin {
  return {
    name: 'forgeway-air-gap-sanitizer',
    renderChunk(code) {
      // Strip all external https:// URLs and non-W3C http:// URLs from compiled JS chunks
      // so both `ui/dist` and single-file `ui/dist-mcp/mcp-app.html` remain 100% air-gapped.
      const cleaned = code
        .replace(/https:\/\/react\.dev\/errors\//g, '/#react-error-')
        .replace(/https:\/\/reactjs\.org\/docs\/error-decoder\.html\?invariant=/g, '/#react-error-')
        .replace(/https:\/\/[a-zA-Z0-9._~:/?#[\]@!$&'()*+,;=%-]*/g, '/#airgap-ref')
        .replace(/http:\/\/(?!www\.w3\.org\/)[a-zA-Z0-9._~:/?#[\]@!$&'()*+,;=%-]*/g, '/#airgap-http-ref');
      return { code: cleaned, map: null };
    },
  };
}

const backendTarget = process.env.FORGEWAY_BACKEND_URL || 'http://127.0.0.1:8789';
const vitePort = Number(process.env.FORGEWAY_VITE_PORT || 5173);

export default defineConfig({
  plugins: [react(), airGapBundleSanitizer()],
  server: {
    host: '127.0.0.1',
    port: Number.isFinite(vitePort) && vitePort > 0 ? vitePort : 5173,
    strictPort: true,
    proxy: {
      '/api': {
        target: backendTarget,
        changeOrigin: true,
        configure: (proxy) => {
          proxy.on('proxyReq', (proxyReq) => {
            if (proxyReq.getHeader('origin')) {
              proxyReq.setHeader('origin', backendTarget);
            }
          });
        },
      },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
    assetsInlineLimit: 0,
    rollupOptions: {
      output: {
        entryFileNames: 'assets/console-[hash].js',
        chunkFileNames: 'assets/chunk-[hash].js',
        assetFileNames: 'assets/console-[hash][extname]',
      },
    },
  },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/testSetup.ts'],
    testTimeout: 30_000,
  },
});
