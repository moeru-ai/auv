import sdkGuide from '../../../../../js/packages/sdk/README.md?raw'
// oxlint-disable-next-line import/default -- Vite exposes raw file contents as the default export.
import runnerSource from '../../../../../js/packages/sdk/src/apis/auv/driver.ts?raw'
import instructions from './skills/auv-playground/SKILL.md?raw'

export const skills = {
  'auv-playground/references/driver.ts': runnerSource,
  'auv-playground/references/sdk.md': sdkGuide,
  'auv-playground/SKILL.md': instructions,
}
