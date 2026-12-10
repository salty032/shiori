import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import '../../app/src/renderer/global.css'
import { installTauriApi } from './tauriApi'

const root = document.getElementById('root')!

async function boot(): Promise<void> {
  await installTauriApi()
  const { default: App } = await import('../../app/src/renderer/src/App')
  root.removeAttribute('data-loading')
  createRoot(root).render(
    <StrictMode>
      <App />
    </StrictMode>,
  )
}

boot().catch((err: unknown) => {
  root.removeAttribute('data-loading')
  root.textContent = `Shiori v2 起動エラー: ${String(err)}`
  root.setAttribute('style', 'padding:24px;color:#e0e0e0;font-family:sans-serif')
})
