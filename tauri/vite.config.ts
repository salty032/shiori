import { resolve } from 'path'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  define: {
    __APP_VERSION__: JSON.stringify('2.0.0-alpha.0'),
  },
  resolve: {
    dedupe: ['react', 'react-dom', 'zustand', '@tanstack/react-virtual'],
  },
  optimizeDeps: {
    include: ['react', 'react-dom', 'zustand', '@tanstack/react-virtual'],
  },
  server: {
    port: 1420,
    strictPort: true,
    host: '127.0.0.1',
    fs: {
      allow: [resolve(__dirname, '..')],
    },
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
})
