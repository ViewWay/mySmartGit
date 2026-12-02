import type { MessageKey } from '../zh'
import { common } from './common'
import { diff } from './diff'
import { errors } from './errors'
import { history } from './history'
import { menu } from './menu'
import { nav } from './nav'
import { operation } from './operation'
import { preferences } from './preferences'
import { projects } from './projects'
import { repository } from './repository'
import { review } from './review'
import { settings } from './settings'
import { stage } from './stage'
import { tools } from './tools'
import { updates } from './updates'

export const en = {
  ...common,
  ...nav,
  ...history,
  ...diff,
  ...stage,
  ...operation,
  ...repository,
  ...review,
  ...tools,
  ...settings,
  ...preferences,
  ...projects,
  ...updates,
  ...errors,
  ...menu,
} satisfies Record<MessageKey, string>
