import { defineConfig, type Plugin } from 'vite';
import react from '@vitejs/plugin-react';

function airGapBundleSanitizer(): Plugin {
  return {
    name: 'makefast-air-gap-sanitizer',
    renderChunk(code) {
      // Strip external React error decoder links so the compiled bundle has zero external https:// URLs.
      const cleaned = code
        .replace(/https:\/\/react\.dev\/errors\//g, '/#react-error-')
        .replace(/https:\/\/reactjs\.org\/docs\/error-decoder\.html\?invariant=/g, '/#react-error-');
      return { code: cleaned, map: null };
    },
  };
}

export default defineConfig({
  plugins: [react(), airGapBundleSanitizer()],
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
  },
});
