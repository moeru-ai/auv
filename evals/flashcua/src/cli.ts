import type { AuvConnection } from '@auv-js/sdk/node'

import { readFile } from 'node:fs/promises'
import { resolve } from 'node:path'

import { connect } from '@auv-js/sdk/node'

/** Parsed command line flags shared by `pnpm probe` and `pnpm mcp`. */
export interface RunnerFlags {
  /** Profile name in `profiles`; both or neither are set. */
  profile?: string
  /** An AUV profiles file holding a paired Device. */
  profiles?: string
}

/**
 * Connects to the paired Device named by `--profiles` and `--profile`, or to
 * the local daemon's own Device when both are absent. `deviceId` is set only
 * for a paired Device.
 */
export async function connectRunner(flags: RunnerFlags, signal: AbortSignal): Promise<{ connection: AuvConnection, deviceId?: string }> {
  if ((flags.profiles === undefined) !== (flags.profile === undefined))
    throw new Error('--profiles and --profile go together')
  if (flags.profiles === undefined || flags.profile === undefined)
    return { connection: await connect({ discover: true, signal }) }
  const paired = await pairedProfile(resolve(flags.profiles), flags.profile)
  const connection = await connect({ credential: paired.credential, endpoint: paired.endpoint, signal, transport: 'grpc' })
  return { connection, deviceId: paired.deviceId }
}

export function count(value: string, flag: string): number {
  const parsed = Number(value)
  if (!Number.isSafeInteger(parsed) || parsed < 0)
    throw new Error(`${flag} must be a non-negative integer`)
  return parsed
}

/**
 * The probe sends desktop frames and injects input, so both ends must be
 * reached over loopback: a port forward to the guest and to the GPU host.
 */
export function loopback(value: string, what: string): URL {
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
