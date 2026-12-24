import process from 'node:process'

import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { parseArgs } from 'node:util'

import { connect } from '@auv-js/sdk/node'

import { EpisodeError, runEpisode } from './episode'
import { openGuest } from './guest'

const USAGE = `Usage: pnpm probe --output <new directory> [options] "<instruction>"

  --profiles <file> --profile <name>  Paired guest from an AUV profiles file.
                                      Without them, the local daemon is used.
  --worker <url>                      FlashCUA worker adapter (default http://127.0.0.1:18234)
  --display-stream                    Hold a primary display capture stream lease
  --max-stream-frame-age <ms>         Oldest stream frame a capture accepts
  --max-size <width>x<height>|native  Fit fetched JPEGs (default 1280x800)
  --max-steps <n>                     Model steps (default 50)
  --wait-ms <ms>                      Pause for a model wait action (default 1000)
  --timeout-ms <ms>                   Whole episode (default 300000)`

// NOTICE: FlashCUA `live/owl_session.py` thumbnails every frame to fit
// 1280x800 before inference, so fetching larger JPEGs only costs encoding
// and transfer. `--max-size native` keeps the Runner's pixels.
const DEFAULT_MAX_SIZE = { height: 800, width: 1280 }
// NOTICE: `serve.mjs` listens on 127.0.0.1:18234 unless OSWORLD_FLASH_PORT is set.
const DEFAULT_WORKER = 'http://127.0.0.1:18234'
// The FlashCUA `noop` action carries no duration; one second matches the
// recorded runs.
const DEFAULT_WAIT_MS = 1000

async function main(): Promise<void> {
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: {
      'display-stream': { default: false, type: 'boolean' },
      'max-size': { type: 'string' },
      'max-steps': { default: '50', type: 'string' },
      'max-stream-frame-age': { type: 'string' },
      'output': { type: 'string' },
      'profile': { type: 'string' },
      'profiles': { type: 'string' },
      'timeout-ms': { default: '300000', type: 'string' },
      'wait-ms': { default: String(DEFAULT_WAIT_MS), type: 'string' },
      'worker': { default: DEFAULT_WORKER, type: 'string' },
    },
  })
  const instruction = positionals.join(' ').trim()
  if (!values.output || !instruction || (values.profiles === undefined) !== (values.profile === undefined))
    throw new Error(USAGE)

  const worker = loopback(values.worker, '--worker')
  const maxSteps = count(values['max-steps'], '--max-steps')
  const waitMs = count(values['wait-ms'], '--wait-ms')
  const timeoutMs = count(values['timeout-ms'], '--timeout-ms')
  const maxStreamFrameAge = values['max-stream-frame-age'] === undefined ? undefined : count(values['max-stream-frame-age'], '--max-stream-frame-age')
  const maxSize = size(values['max-size'])

  const directory = resolve(values.output)
  // A new directory per episode, so frames and results of two runs never mix.
  await mkdir(directory, { mode: 0o700 })
  const signal = AbortSignal.timeout(timeoutMs)

  const paired = values.profiles && values.profile ? await pairedProfile(resolve(values.profiles), values.profile) : undefined
  const connection = paired
    ? await connect({ credential: paired.credential, endpoint: paired.endpoint, signal, transport: 'grpc' })
    : await connect({ discover: true, signal })
  const guest = await openGuest(connection, { deviceId: paired?.deviceId, displayStream: values['display-stream'], maxSize, maxStreamFrameAge }, signal)

  try {
    const result = await runEpisode({ directory, guest, instruction, maxSteps, signal, waitMs, worker })
    await writeFile(join(directory, 'result.json'), JSON.stringify(result, null, 2))
    console.info(result.lastAction ?? result.steps.at(-1)?.stopped ?? 'Reached --max-steps', `after ${result.steps.length} steps`)
  }
  catch (error) {
    if (error instanceof EpisodeError)
      await writeFile(join(directory, 'partial.json'), JSON.stringify(error.partial, null, 2))
    throw error
  }
  finally {
    await guest.close()
  }
}

main().catch((error: unknown) => {
  console.error(error)
  process.exitCode = 1
})

function count(value: string, flag: string): number {
  const parsed = Number(value)
  if (!Number.isSafeInteger(parsed) || parsed < 0)
    throw new Error(`${flag} must be a non-negative integer`)
  return parsed
}

/**
 * The probe sends desktop frames and injects input, so both ends must be
 * reached over loopback: a port forward to the guest and to the GPU host.
 */
function loopback(value: string, what: string): URL {
  const url = new URL(value)
  if (url.protocol !== 'http:' || !['127.0.0.1', '[::1]', 'localhost'].includes(url.hostname))
    throw new Error(`${what} must be an http loopback URL, got ${value}`)
  return url
}

/** Reads one paired Device profile (`device_id`, `device_credential`, `endpoint`) of an AUV profiles file. */
async function pairedProfile(file: string, name: string) {
  const profile = (JSON.parse(await readFile(file, 'utf8')) as { profiles?: Record<string, Record<string, unknown>> }).profiles?.[name]
  const { device_credential: credential, device_id: deviceId, endpoint } = profile ?? {}
  if (typeof deviceId !== 'string' || !deviceId || typeof credential !== 'string' || !credential || typeof endpoint !== 'string')
    throw new Error(`Profile ${name} in ${file} is not a paired Device`)
  loopback(endpoint, `Profile ${name} endpoint`)
  return { credential, deviceId, endpoint }
}

function size(value: string | undefined): undefined | { height: number, width: number } {
  if (value === undefined)
    return DEFAULT_MAX_SIZE
  if (value === 'native')
    return undefined
  const match = /^(\d+)x(\d+)$/.exec(value)
  if (!match || Number(match[1]) === 0 || Number(match[2]) === 0)
    throw new Error('--max-size must be <width>x<height> or native')
  return { height: Number(match[2]), width: Number(match[1]) }
}
