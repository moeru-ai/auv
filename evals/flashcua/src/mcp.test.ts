import type { Buffer } from 'node:buffer'

import type { Tool, ToolResult } from './tools'

import { PassThrough } from 'node:stream'

import { describe, expect, it, vi } from 'vitest'

import { serveMcp } from './mcp'

interface Response { error?: { code: number, message: string }, id: unknown, result?: any }

// One server over in-memory stdio. `send` writes JSON-RPC lines; `next`
// resolves with the next response line.
function server(tools: Tool[], callTimeoutMs = 5000) {
  const input = new PassThrough()
  const output = new PassThrough()
  const responses: Response[] = []
  const waiters: Array<(response: Response) => void> = []
  let buffered = ''
  output.on('data', (chunk: Buffer) => {
    buffered += chunk.toString()
    let newline = buffered.indexOf('\n')
    while (newline >= 0) {
      const response = JSON.parse(buffered.slice(0, newline)) as Response
      buffered = buffered.slice(newline + 1)
      const waiter = waiters.shift()
      if (waiter)
        waiter(response)
      else
        responses.push(response)
      newline = buffered.indexOf('\n')
    }
  })
  const served = serveMcp(tools, { callTimeoutMs, input, output })
  return {
    end: async () => {
      input.end()
      await served
    },
    next: () => new Promise<Response>(resolve => responses.length ? resolve(responses.shift()!) : waiters.push(resolve)),
    send: (message: unknown) => input.write(`${typeof message === 'string' ? message : JSON.stringify(message)}\n`),
  }
}

function tool(name: string, call: Tool['call']): Tool {
  return { call, description: name, inputSchema: { type: 'object' }, name }
}

const text = (value: string): ToolResult => ({ content: [{ text: value, type: 'text' }] })

describe('serveMcp', () => {
  it('negotiates the protocol version, lists tools and answers ping', async () => {
    const mcp = server([tool('echo', async () => text('ok'))])

    mcp.send({ id: 1, jsonrpc: '2.0', method: 'initialize', params: { capabilities: {}, clientInfo: { name: 't', version: '0' }, protocolVersion: '2025-03-26' } })
    mcp.send({ jsonrpc: '2.0', method: 'notifications/initialized' })
    mcp.send({ id: 2, jsonrpc: '2.0', method: 'initialize', params: { protocolVersion: '1999-01-01' } })
    mcp.send({ id: 3, jsonrpc: '2.0', method: 'tools/list' })
    mcp.send({ id: 'p', jsonrpc: '2.0', method: 'ping' })

    expect(await mcp.next()).toEqual({ id: 1, jsonrpc: '2.0', result: { capabilities: { tools: {} }, protocolVersion: '2025-03-26', serverInfo: { name: 'auv-flashcua', version: '0.0.0' } } })
    expect((await mcp.next()).result.protocolVersion).toBe('2025-06-18')
    expect(await mcp.next()).toEqual({ id: 3, jsonrpc: '2.0', result: { tools: [{ description: 'echo', inputSchema: { type: 'object' }, name: 'echo' }] } })
    expect(await mcp.next()).toEqual({ id: 'p', jsonrpc: '2.0', result: {} })
    await mcp.end()
  })

  it('runs tool calls one at a time in arrival order', async () => {
    const events: string[] = []
    let releaseFirst!: () => void
    const first = new Promise<void>((resolve) => {
      releaseFirst = resolve
    })
    const mcp = server([
      tool('click', async () => {
        events.push('click start')
        await first
        events.push('click end')
        return text('clicked')
      }),
      tool('type', async (args) => {
        events.push('type start')
        return text(String((args as { text: string }).text))
      }),
    ])

    mcp.send({ id: 1, jsonrpc: '2.0', method: 'tools/call', params: { arguments: {}, name: 'click' } })
    mcp.send({ id: 2, jsonrpc: '2.0', method: 'tools/call', params: { arguments: { text: 'hi' }, name: 'type' } })
    // `ping` is not queued behind the running click.
    mcp.send({ id: 3, jsonrpc: '2.0', method: 'ping' })
    expect(await mcp.next()).toMatchObject({ id: 3 })
    expect(events).toEqual(['click start'])

    releaseFirst()
    expect(await mcp.next()).toEqual({ id: 1, jsonrpc: '2.0', result: text('clicked') })
    expect(await mcp.next()).toEqual({ id: 2, jsonrpc: '2.0', result: text('hi') })
    expect(events).toEqual(['click start', 'click end', 'type start'])
    await mcp.end()
  })

  it('aborts a cancelled call and sends no response for it', async () => {
    const aborted = vi.fn()
    const mcp = server([
      tool('slow', async (_, signal) => {
        await new Promise(resolve => signal.addEventListener('abort', resolve, { once: true }))
        aborted(signal.reason)
        return text('late')
      }),
      tool('fast', async () => text('fast')),
    ])

    mcp.send({ id: 1, jsonrpc: '2.0', method: 'tools/call', params: { name: 'slow' } })
    mcp.send({ id: 2, jsonrpc: '2.0', method: 'tools/call', params: { name: 'fast' } })
    mcp.send({ jsonrpc: '2.0', method: 'notifications/cancelled', params: { reason: 'user', requestId: 1 } })

    expect(await mcp.next()).toEqual({ id: 2, jsonrpc: '2.0', result: text('fast') })
    expect(aborted).toHaveBeenCalledOnce()
    await mcp.end()
  })

  it('bounds each call with the call timeout', async () => {
    const mcp = server([
      tool('wait', async (_, signal) => {
        await new Promise(resolve => signal.addEventListener('abort', resolve, { once: true }))
        return { content: [{ text: String(signal.reason), type: 'text' }], isError: true }
      }),
    ], 20)

    mcp.send({ id: 1, jsonrpc: '2.0', method: 'tools/call', params: { name: 'wait' } })

    expect(await mcp.next()).toMatchObject({ id: 1, result: { content: [{ text: expect.stringContaining('TimeoutError') }], isError: true } })
    await mcp.end()
  })

  it('answers protocol errors with JSON-RPC error codes', async () => {
    const mcp = server([tool('throws', async () => {
      throw new Error('boom')
    })])

    mcp.send('{not json')
    mcp.send([{ id: 1, jsonrpc: '2.0', method: 'ping' }])
    mcp.send({ id: 2, jsonrpc: '2.0', method: 'resources/list' })
    mcp.send({ id: 3, jsonrpc: '2.0', method: 'tools/call', params: { name: 'missing' } })
    mcp.send({ id: 4, jsonrpc: '2.0', method: 'tools/call', params: { name: 'throws' } })

    expect(await mcp.next()).toMatchObject({ error: { code: -32700 }, id: null })
    expect(await mcp.next()).toMatchObject({ error: { code: -32600 }, id: null })
    expect(await mcp.next()).toMatchObject({ error: { code: -32601 }, id: 2 })
    expect(await mcp.next()).toMatchObject({ error: { code: -32602, message: 'Unknown tool: missing' }, id: 3 })
    // A throwing tool is a tool error, not a protocol error.
    expect(await mcp.next()).toEqual({ id: 4, jsonrpc: '2.0', result: { content: [{ text: 'Error: boom', type: 'text' }], isError: true } })
    await mcp.end()
  })
})
