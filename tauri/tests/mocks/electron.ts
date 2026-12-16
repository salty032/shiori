export const mockAppState = {
  userData: '',
  locale: 'ja-JP',
}

export const app = {
  getPath: () => mockAppState.userData,
  getLocale: () => mockAppState.locale,
  isPackaged: false,
  getName: () => 'Shiori',
  getVersion: () => '1.9.3',
}

export default { app }
