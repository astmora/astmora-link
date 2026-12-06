import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { brotliCompressSync, constants as zlibConstants, gzipSync } from 'node:zlib';
import { defineConfig, type Plugin } from 'vite';
import react from '@vitejs/plugin-react';

/**
 * Pre-compresses built text assets (.js, .css, .svg) into sibling `.br` and `.gz` files
 * so Rust's `rust-embed` servers can serve zero-copy pre-compressed payloads with zero
 * runtime CPU overhead and zero extra Cargo dependencies.
 */
function precompressAssets(): Plugin {
  const compressible = /\.(js|css|svg)$/i;
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      const st = statSync(full);
      if (st.isDirectory()) {
        walk(full);
        continue;
      }
      if (!compressible.test(entry) || st.size < 1024) continue;
      const raw = readFileSync(full);
      const gz = gzipSync(raw, { level: 9 });
      if (gz.length < raw.length) {
        writeFileSync(`${full}.gz`, gz);
      }
      const br = brotliCompressSync(raw, {
        params: {
          [zlibConstants.BROTLI_PARAM_QUALITY]: 9,
          [zlibConstants.BROTLI_PARAM_SIZE_HINT]: raw.length,
        },
      });
      if (br.length < raw.length) {
        writeFileSync(`${full}.br`, br);
      }
    }
  };
  return {
    name: 'moralink-precompress-assets',
    apply: 'build',
    closeBundle() {
      walk(join(process.cwd(), 'dist'));
    },
  };
}

const devControlPort = process.env.VITE_CONTROL_PORT || '16888';

export default defineConfig({
  plugins: [react(), precompressAssets()],
  base: './',
  server: {
    host: '0.0.0.0',
    port: 16882,
    proxy: {
      '/api': `http://127.0.0.1:${devControlPort}`,
      '/ws': {
        target: `ws://127.0.0.1:${devControlPort}`,
        ws: true,
      },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes('node_modules/@xterm/')) return 'vendor-xterm';
          if (id.includes('node_modules/lucide-react/')) return 'vendor-icons';
          if (id.includes('node_modules/react/') || id.includes('node_modules/react-dom/')) {
            return 'vendor-react';
          }
          return undefined;
        },
      },
    },
  },
});
