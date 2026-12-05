import type { CodeModeRequest, CodemodeResult } from '@exterioragentprotocol/sdk/client/codemode'

// oxlint-disable-next-line import/default -- Vite exposes its worker constructor as the default export.
import CodeModeWorker from '@exterioragentprotocol/sdk/client/codemode/worker?worker'

import { createMcpApp } from '@exterioragentprotocol/sdk/client'
import { createBrowserCodeModeSandbox, createCodeModeSession, registerCodeMode } from '@exterioragentprotocol/sdk/client/codemode'

import { version } from '../../../package.json'
import { useDeviceTarget } from '../device/device-target'
import { runAgent } from './agent-execution'

const description = 'Run JavaScript with the AUV SDK (`auv`) on the selected Device or mock desktop. Read the `auv-playground` skill for SDK usage.'

/** Connects tool calls to the selected Device for the active ACP conversation. */
export class CodeModeHost {
  readonly #session = createCodeModeSession({
    run: request => this.#runInSandbox(request),
  })

  #sessionId?: string
  #stopWatchingDevice?: () => void

  cancel(): void {
    this.#session.cancel()
  }

  close(): void {
    this.setSession(undefined)
  }

  async createServerFactory() {
    const { skills } = await import('./skills')
    return createMcpApp({
      configure: server => registerCodeMode(server, { description, run: request => this.#execute(request), tools: [] }),
      name: 'auv-playground',
      skills,
      version,
    })
  }

  setSession(sessionId: string | undefined): void {
    if (sessionId === this.#sessionId)
      return
    this.#session.reset()
    this.#sessionId = sessionId
    if (sessionId === undefined) {
      this.#stopWatchingDevice?.()
      this.#stopWatchingDevice = undefined
      return
    }
    this.#stopWatchingDevice ??= useDeviceTarget.subscribe(state => state.backend, () => this.#session.reset())
  }

  #execute(request: CodeModeRequest): Promise<CodemodeResult> {
    if (this.#sessionId === undefined)
      throw new Error('This ACP session is not active in the playground.')
    return this.#session.run(request)
  }

  #runInSandbox(request: CodeModeRequest & { store: Record<string, unknown> }): Promise<CodemodeResult> {
    return runAgent(request, async ({ globals }, runSignal) => {
      const { default: sdkSource } = await import('virtual:auv-agent-sdk')
      const sandbox = createBrowserCodeModeSandbox({
        createWorker: () => new CodeModeWorker(),
        globals,
        memoryLimitBytes: 64 * 1024 * 1024,
        setup: [sdkSource, 'const { auv } = sdk;'],
        tools: [],
      })
      try {
        return await sandbox.run({ ...request, signal: runSignal })
      }
      finally {
        sandbox.close()
      }
    })
  }
}
