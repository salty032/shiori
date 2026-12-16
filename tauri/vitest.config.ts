import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))

export default {
  root: __dirname,
  resolve: {
    alias: {
      electron: path.resolve(__dirname, 'tests/mocks/electron.ts'),
      'electron-updater': path.resolve(__dirname, 'tests/mocks/electron-updater.ts'),
      'better-sqlite3': path.resolve(__dirname, 'tests/mocks/better-sqlite3.ts'),
    },
  },
  test: {
    environment: 'node',
    include: ['tests/**/*.test.ts'],
    testTimeout: 30000,
  },
}
