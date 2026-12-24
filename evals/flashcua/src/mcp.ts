import type { Readable, Writable } from 'node:stream'

import type { Tool } from './tools'

import { createInterface } from 'node:readline'

export interface McpServerOptions {
  /** Per tool call limit, in milliseconds. */
  callTimeoutMs: number
  input: Readable
  output: Writable
  /** Stops reading requests and aborts the queued and running tool calls. */
  signal?: AbortSignal
}

interface Request {
  id?: null | number | string
  method?: unknown
  params?: { arguments?: unknown, name?: unknown, protocolVersion?: unknown, requestId?: unknown }
}

// Newest first; `initialize` answers with the client's version when it is
// listed here, otherwise with the newest.
const PROTOCOL_VERSIONS = ['2025-06-18', '2025-03-26', '2024-11-05']

/**
 * Serves `tools` as an MCP server over stdio: newline-delimited JSON-RPC 2.0
 * on `input` and `output`. Resolves after `input` ends (or `signal` aborts)
 * and the last tool call finished.
 *
 * Tool calls run one at a time in arrival order, because they drive one
 * desktop: a click and the text typed after it must not race. `ping` and
 * `tools/list` answer at once.
 *
 * NOTICE: The official `@modelcontextprotocol/sdk` was not used. Adding it
 * (express, hono, ajv and more) re-resolved other workspace packages' peers
 * and grew `pnpm-lock.yaml` by about 700 lines; this server needs only
 * `initialize`, `ping`, `tools/list`, `tools/call` and
 * `notifications/cancelled` over stdio. Switch when the workspace already
 * carries the SDK.
 */
export async function serveMcp(tools: readonly Tool[], { callTimeoutMs, input, output, signal }: McpServerOptions): Promise<void> {
  const byName = new Map(tools.map(tool => [tool.name, tool]))
  const running = new Map<number | string, AbortController>()
  let queue = Promise.resolve()

  const send = (message: Record<string, unknown>) => output.write(`${JSON.stringify({ jsonrpc: '2.0', ...message })}\n`)
  const reply = (id: null | number | string | undefined, result: unknown) => send({ id, result })
  const fail = (id: null | number | string | undefined, code: number, message: string) => send({ error: { code, message }, id })

  const call = (id: number | string, params: Request['params']) => {
    const tool = typeof params?.name === 'string' ? byName.get(params.name) : undefined
    if (!tool) {
      fail(id, -32602, `Unknown tool: ${String(params?.name)}`)
      return
    }
    const controller = new AbortController()
    running.set(id, controller)
    queue = queue.then(async () => {
      const callSignal = AbortSignal.any([controller.signal, AbortSignal.timeout(callTimeoutMs), ...(signal ? [signal] : [])])
      try {
        // A call cancelled while queued never reaches the desktop.
        if (callSignal.aborted)
          return
        const result = await tool.call(params?.arguments, callSignal).catch((error: unknown) => ({
          content: [{ text: String(error), type: 'text' }],
          isError: true,
        }))
        // MCP: no response for a cancelled request.
        if (!controller.signal.aborted)
          reply(id, result)
      }
      finally {
        running.delete(id)
      }
    })
  }

  const receive = (line: string) => {
    if (line.trim() === '')
      return
    let message: unknown
    try {
      message = JSON.parse(line)
    }
    catch {
      fail(null, -32700, 'Parse error')
      return
    }
    if (typeof message !== 'object' || message === null || Array.isArray(message)) {
      // JSON-RPC batches were removed in MCP 2025-06-18.
      fail(null, -32600, 'Invalid request')
      return
    }
    const { id, method, params } = message as Request
    if (id === undefined || id === null) {
      if (method === 'notifications/cancelled' && (typeof params?.requestId === 'string' || typeof params?.requestId === 'number'))
        running.get(params.requestId)?.abort()
      // Other notifications, such as `notifications/initialized`, need no action.
      return
    }
    switch (method) {
      case 'initialize': {
        const requested = params?.protocolVersion
        reply(id, {
          capabilities: { tools: {} },
          protocolVersion: typeof requested === 'string' && PROTOCOL_VERSIONS.includes(requested) ? requested : PROTOCOL_VERSIONS[0],
          serverInfo: { name: 'auv-flashcua', version: '0.0.0' },
        })
        return
      }
      case 'ping':
        reply(id, {})
        return
      case 'tools/call':
        call(id, params)
        return
      case 'tools/list':
        reply(id, { tools: tools.map(({ description, inputSchema, name }) => ({ description, inputSchema, name })) })
        return
      default:
        fail(id, -32601, `Method not found: ${String(method)}`)
    }
  }

  const lines = createInterface({ crlfDelay: Infinity, input })
  const stop = () => {
    lines.close()
    for (const controller of running.values())
      controller.abort()
  }
  signal?.addEventListener('abort', stop, { once: true })
  try {
    for await (const line of lines)
      receive(line)
  }
  finally {
    signal?.removeEventListener('abort', stop)
  }
  await queue
}
