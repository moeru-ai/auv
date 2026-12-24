import { describe, expect, it } from 'vitest'

import { parseActions, screenPoint } from './actions'

describe('parseActions', () => {
  it('accepts every action kind FlashCUA emits', () => {
    const reply = [['move', 0, 500], ['click', 1000, 1000], ['double', 1, 2], ['keys', 'ctrl', 'a'], ['type', '你好'], ['wait'], ['done']]
    expect(parseActions(reply)).toEqual(reply)
  })

  it.each([
    ['a coordinate above the unit range', ['click', 1001, 501]],
    ['a string coordinate', ['move', '2', 30]],
    ['a line break in text', ['type', 'a\nb']],
    ['a key name with a space', ['keys', 'x y']],
    ['the FlashCUA unsupported sentinel', ['unsupported']],
    ['FAIL with an argument', ['fail', 1]],
  ])('rejects the whole reply for %s', (_, action) => {
    expect(parseActions([['click', 12, 13], action])).toBeUndefined()
  })

  it('rejects a decision that is not last, and empty or oversized replies', () => {
    expect(parseActions([['done'], ['click', 1, 1]])).toBeUndefined()
    expect(parseActions([])).toBeUndefined()
    expect(parseActions(Array.from({ length: 9 }, () => ['wait']))).toBeUndefined()
    expect(parseActions('click')).toBeUndefined()
  })
})

describe('screenPoint', () => {
  it('maps normalized units onto the capture bounds, not the image size', () => {
    const bounds = { height: 600, width: 900, x: -900, y: 100 }
    expect(screenPoint(200, 400, bounds)).toEqual({ x: -720, y: 340 })
    expect(screenPoint(0, 0, bounds)).toEqual({ x: -900, y: 100 })
  })

  it('keeps the far edge inside the bounds', () => {
    expect(screenPoint(1000, 1000, { height: 1080, width: 1920, x: 0, y: 0 })).toEqual({ x: 1919, y: 1079 })
  })
})
