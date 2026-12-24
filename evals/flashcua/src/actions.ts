/**
 * One action of a FlashCUA worker reply, as `actions_from_ril` in
 * `live/owl_ril.py` emits it at the pinned commit (see README). Pointer
 * coordinates are normalized to `[0, UNITS]` over the screenshot the model saw.
 */
export type Action
  = | readonly ['click' | 'double' | 'move', number, number]
    | readonly ['done' | 'fail' | 'wait']
    | readonly ['keys', ...string[]]
    | readonly ['type', string]

/** An action that reaches the guest as input. */
export type InputAction = Exclude<Action, readonly ['done' | 'fail' | 'wait']>

/** A logical screen rectangle, as `CapturedFrame.bounds`. */
export interface ScreenRect {
  height: number
  width: number
  x: number
  y: number
}

// NOTICE: `OwlSession._settings` in FlashCUA `live/owl_session.py` sets
// `units = (1000, 1000)`. Change both sides together.
export const UNITS = 1000

// Bounds of one reply. The worker emits one action, or a short
// select-all/type/enter sequence; anything larger is not a FlashCUA reply.
const MAX_ACTIONS = 8
const MAX_KEYS = 4
const MAX_TEXT = 300

/**
 * Returns the reply's actions when every one of them is valid, otherwise
 * `undefined`. The whole reply is checked before its first action runs, so a
 * malformed suffix never leaves a shortcut or text entry half delivered.
 * FlashCUA's own `["unsupported"]` sentinel is rejected here too.
 */
export function parseActions(actions: unknown): Action[] | undefined {
  if (!Array.isArray(actions) || actions.length === 0 || actions.length > MAX_ACTIONS)
    return undefined
  const valid = actions.every((action: unknown, index) => {
    if (!Array.isArray(action))
      return false
    const [op, ...args] = action as unknown[]
    switch (op) {
      case 'click':
      case 'double':
      case 'move':
        return args.length === 2 && args.every(n => typeof n === 'number' && Number.isFinite(n) && n >= 0 && n <= UNITS)
      case 'done':
      case 'fail':
        // OSWorld scores FAIL as an answer on infeasible tasks, so it only
        // ends a reply; it is never a fallback for a rejected reply.
        return args.length === 0 && index === actions.length - 1
      case 'keys':
        return args.length > 0 && args.length <= MAX_KEYS && args.every(k => typeof k === 'string' && /^\w{1,32}$/.test(k))
      case 'type':
        return args.length === 1 && typeof args[0] === 'string' && args[0].length > 0 && args[0].length <= MAX_TEXT && !/[\r\n\0]/.test(args[0])
      case 'wait':
        return args.length === 0
      default:
        return false
    }
  })
  return valid ? actions as Action[] : undefined
}

/**
 * Maps a normalized point onto the logical screen bounds of the capture the
 * model saw. The image size is irrelevant: a downscaled JPEG covers the same
 * bounds. `UNITS` lands one point inside the far edge, which is exclusive.
 */
export function screenPoint(x: number, y: number, bounds: ScreenRect): { x: number, y: number } {
  return {
    x: bounds.x + Math.min(x / UNITS * bounds.width, bounds.width - 1),
    y: bounds.y + Math.min(y / UNITS * bounds.height, bounds.height - 1),
  }
}
