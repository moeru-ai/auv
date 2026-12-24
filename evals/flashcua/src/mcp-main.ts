import process from 'node:process'

import { parseArgs } from 'node:util'

import { connectRunner, count } from './cli'
import { openGuest } from './guest'
import { serveMcp } from './mcp'
import { createTools } from './tools'

const USAGE = `Usage: pnpm mcp [options]

Serves capture and input tools for one desktop as an MCP server over stdio.

  --profiles <file> --profile <name>  Paired guest from an AUV profiles file.
                                      Without them, the local daemon is used.
  --display-stream                    Hold a primary display capture stream lease
  --max-stream-frame-age <ms>         Oldest stream frame a capture accepts
  --call-timeout-ms <ms>              Per tool call (default 30000)`

// Connecting and opening the stream lease; a tool call has its own limit.
const OPEN_TIMEOUT_MS = 30_000

async function main(): Promise<void> {
  const { values } = parseArgs({
    options: {
      'call-timeout-ms': { default: '30000', type: 'string' },
      'display-stream': { default: false, type: 'boolean' },
      'help': { default: false, type: 'boolean' },
      'max-stream-frame-age': { type: 'string' },
      'profile': { type: 'string' },
      'profiles': { type: 'string' },
    },
  })
  if (values.help) {
    // stdout carries only JSON-RPC.
    console.error(USAGE)
    return
  }
  const callTimeoutMs = count(values['call-timeout-ms'], '--call-timeout-ms')
  const maxStreamFrameAge = values['max-stream-frame-age'] === undefined ? undefined : count(values['max-stream-frame-age'], '--max-stream-frame-age')

  const opening = AbortSignal.timeout(OPEN_TIMEOUT_MS)
  const { connection, deviceId } = await connectRunner(values, opening)
  const guest = await openGuest(connection, { deviceId, displayStream: values['display-stream'], maxStreamFrameAge }, opening)

  const stop = new AbortController()
  process.once('SIGINT', () => stop.abort())
  process.once('SIGTERM', () => stop.abort())
  try {
    await serveMcp(createTools(guest), { callTimeoutMs, input: process.stdin, output: process.stdout, signal: stop.signal })
  }
  finally {
    await guest.close()
  }
}

main().catch((error: unknown) => {
  console.error(error)
  process.exitCode = 1
})
