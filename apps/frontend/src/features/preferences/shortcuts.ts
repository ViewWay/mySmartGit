/** 快捷键清单：快捷键浮层与设置窗口的「快捷键」页共用同一份，label 为 i18n 键。 */
export const SHORTCUT_ENTRIES: ReadonlyArray<readonly [string, string]> = [
  ['⌘ F', 'shortcuts.focusSearch'],
  ['⌘ ⇧ F', 'shortcuts.fetchNow'],
  ['⌘ ↵', 'shortcuts.openStaging'],
  ['T', 'shortcuts.toggleView'],
  ['W', 'shortcuts.toggleWide'],
  ['⌘ + / −', 'shortcuts.fontZoom'],
  ['⌘ 0', 'shortcuts.fontReset'],
  ['⌘ /', 'shortcuts.toggleTheme'],
  ['?', 'shortcuts.showShortcuts'],
]
