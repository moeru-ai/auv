import type { Guest, InputReceipt } from './guest'

import { Buffer } from 'node:buffer'

import { ImageEncoding, InputDeliveryPath } from '@auv-js/sdk/node'
import { z } from 'zod'

/** One MCP tool: its listing and a call that validates its own arguments. */
export interface Tool {
  call: (args: unknown, signal: AbortSignal) => Promise<ToolResult>
  description: string
  /** JSON Schema of the arguments, for `tools/list`. */
  inputSchema: Record<string, unknown>
  name: string
}

/** An MCP `tools/call` result. */
export interface ToolResult {
  content: Array<{ data: string, mimeType: string, type: 'image' } | { text: string, type: 'text' }>
  isError?: true
  structuredContent?: Record<string, unknown>
}

// NOTICE: FlashCUA `live/owl_session.py` thumbnails every frame to fit
// 1280x800 before inference, the same default as `pnpm probe --max-size`.
const DEFAULT_IMAGE_SIZE = { height: 800, width: 1280 }
// NOTICE: MCP image content is base64 inside one JSON-RPC line, so one
// response must stay small. A 1920 px edge fits a 1080p frame at its native
// size; larger displays are scaled down, never sent whole.
const MAX_IMAGE_EDGE = 1920

const point = { x: z.number().describe('Logical screen x, as `bounds` of capture_display'), y: z.number().describe('Logical screen y') }

/**
 * The MCP tools of one guest: one tool per operation the FlashCUA probe
 * performs. Captures answer with a `CaptureRef` and metadata; pixels leave
 * the Runner only through `get_capture_image`, bounded in size. Input tools
 * answer with the typed `InputActionResult` delivery receipt, which does not
 * verify the task.
 */
export function createTools(guest: Guest): Tool[] {
  // TODO(flashcua-mcp-stream-tools): the capture stream lease is held for the
  // server's lifetime (`pnpm mcp --display-stream`), not opened by a tool. Add
  // lease tools only when an MCP client must switch targets mid-session.
  return [
    defineTool(
      'capture_display',
      'Captures the primary display. Returns its capture ID, logical screen bounds, pixel size, scale factor, a ThumbHash preview and where the pixels came from (one-shot or a capture stream); never pixels. Fetch pixels with get_capture_image.',
      z.object({}),
      async (_, signal) => {
        const { bounds, evidence, pixelSize, scaleFactor, thumbhash } = await guest.capture(signal)
        return structured({
          ...evidence,
          bounds,
          pixelSize,
          scaleFactor,
          ...(thumbhash.length > 0 && { thumbhash: Buffer.from(thumbhash).toString('base64') }),
        })
      },
    ),
    defineTool(
      'get_capture_image',
      `Returns the pixels of a capture made by capture_display, fitted inside maxWidth x maxHeight (at most ${MAX_IMAGE_EDGE}, never enlarged) and encoded as JPEG or PNG. Fails once the Runner evicted the capture.`,
      z.object({
        captureId: z.string().min(1),
        format: z.enum(['jpeg', 'png']).default('jpeg'),
        maxHeight: z.int().min(1).max(MAX_IMAGE_EDGE).default(DEFAULT_IMAGE_SIZE.height),
        maxWidth: z.int().min(1).max(MAX_IMAGE_EDGE).default(DEFAULT_IMAGE_SIZE.width),
      }),
      async ({ captureId, format, maxHeight, maxWidth }, signal) => {
        const encoding = format === 'png' ? ImageEncoding.PNG : ImageEncoding.JPEG
        const image = await guest.image(captureId, { encoding, maxSize: { height: maxHeight, width: maxWidth } }, signal)
        if (image.encoding !== encoding || image.data.length === 0)
          return failure(`GetCaptureImage returned no ${format.toUpperCase()}`)
        const mimeType = `image/${format}`
        const metadata = { bytes: image.data.length, captureId, height: image.height, mimeType, width: image.width }
        return {
          content: [{ data: Buffer.from(image.data).toString('base64'), mimeType, type: 'image' }, { text: JSON.stringify(metadata), type: 'text' }],
          structuredContent: metadata,
        }
      },
    ),
    defineTool(
      'click',
      'Clicks the left button at a logical screen point; count 2 is one double click.',
      z.object({ ...point, count: z.union([z.literal(1), z.literal(2)]).default(1) }),
      async ({ count, x, y }, signal) => receipt(await guest.input({ count, kind: 'click', x, y }, signal)),
    ),
    defineTool(
      'move_mouse',
      'Moves the pointer to a logical screen point.',
      z.object(point),
      async ({ x, y }, signal) => receipt(await guest.input({ kind: 'move', x, y }, signal)),
    ),
    defineTool(
      'press_keys',
      'Presses one key combination in the focused application, for example ["ctrl", "a"] or ["return"]. Keys are AUV key names.',
      z.object({ keys: z.array(z.string().regex(/^\w{1,32}$/)).min(1).max(8) }),
      async ({ keys }, signal) => receipt(await guest.input({ keys, kind: 'keys' }, signal)),
    ),
    defineTool(
      'type_text',
      'Types text into the focused application.',
      z.object({ text: z.string().min(1) }),
      async ({ text }, signal) => receipt(await guest.input({ kind: 'type', text }, signal)),
    ),
  ]
}

function defineTool<Schema extends z.ZodObject>(
  name: string,
  description: string,
  input: Schema,
  run: (args: z.output<Schema>, signal: AbortSignal) => Promise<ToolResult>,
): Tool {
  return {
    async call(args, signal) {
      // MCP reports invalid arguments as a tool error the model can read.
      const parsed = input.safeParse(args ?? {})
      if (!parsed.success)
        return failure(`Invalid arguments: ${z.prettifyError(parsed.error)}`)
      try {
        return await run(parsed.data, signal)
      }
      catch (error) {
        return failure(String(error))
      }
    },
    description,
    inputSchema: z.toJSONSchema(input, { io: 'input' }),
    name,
  }
}

function failure(text: string): ToolResult {
  return { content: [{ text, type: 'text' }], isError: true }
}

/**
 * The delivery receipt as plain JSON with enum names. An unsuccessful or
 * uncertain delivery is a tool error; the client must not blindly retry it.
 */
function receipt({ action, durationMs, error, operation, progress }: InputReceipt): ToolResult {
  const result = structured({
    attempts: action?.attempts.map(attempt => ({ message: attempt.message, path: InputDeliveryPath[attempt.path], succeeded: attempt.succeeded })),
    delivered: error === undefined,
    durationMs,
    error,
    operation,
    progress: progress?.case,
    selectedPath: action && InputDeliveryPath[action.selectedPath],
    verified: action?.verified,
  })
  return error === undefined ? result : { ...result, isError: true }
}

function structured(value: Record<string, unknown>): ToolResult {
  // Older MCP clients read only `content`; keep both in sync.
  const structuredContent = JSON.parse(JSON.stringify(value)) as Record<string, unknown>
  return { content: [{ text: JSON.stringify(structuredContent), type: 'text' }], structuredContent }
}
