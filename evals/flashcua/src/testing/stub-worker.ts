import type { AddressInfo } from 'node:net'

import { Buffer } from 'node:buffer'
import { createServer } from 'node:http'

import { BINARY_STEP_TYPE } from '../worker'

/** One step the stub received: the metadata line and the JPEG after it. */
export interface StubStep {
  jpeg: Buffer
  metadata: { elapsed_ms: number, instruction: string, session: string, step: number }
}

export interface StubWorker {
  close: () => Promise<void>
  steps: StubStep[]
  url: URL
}

/**
 * A loopback stand-in for FlashCUA `live/osworld/serve.mjs`: it parses a
 * binary step the way the adapter does (JSON line, LF, a JPEG that starts
 * with SOI) and answers `reply(step)` instead of running a model. A reply
 * that throws becomes HTTP 500, like a worker error.
 */
export async function startStubWorker(reply: (step: StubStep) => unknown): Promise<StubWorker> {
  const steps: StubStep[] = []
  const server = createServer(async (request, response) => {
    try {
      if (request.method !== 'POST' || request.url !== '/step' || request.headers['content-type'] !== BINARY_STEP_TYPE)
        throw new Error('Expected a binary POST /step')
      const chunks: Buffer[] = []
      for await (const chunk of request)
        chunks.push(chunk as Buffer)
      const body = Buffer.concat(chunks)
      const end = body.indexOf(10)
      if (end <= 0 || body[end + 1] !== 0xFF || body[end + 2] !== 0xD8)
        throw new Error('Invalid JPEG')
      const step: StubStep = { jpeg: body.subarray(end + 1), metadata: JSON.parse(body.toString('utf8', 0, end)) }
      steps.push(step)
      const answer = { ril: '', timing: { infer_ms: 0 }, ...reply(step) as object }
      response.writeHead(200, { 'Content-Type': 'application/json' })
      response.end(JSON.stringify(answer))
    }
    catch (error) {
      response.writeHead(500)
      response.end(String(error))
    }
  })
  await new Promise<void>(ready => server.listen(0, '127.0.0.1', ready))
  const { port } = server.address() as AddressInfo
  return {
    close: () => new Promise<void>((done, fail) => {
      server.close(error => error ? fail(error) : done())
      server.closeAllConnections()
    }),
    steps,
    url: new URL(`http://127.0.0.1:${port}`),
  }
}
