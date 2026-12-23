import { beforeEach, describe, expect, it } from 'vitest'

import { actions, agentHistory, scriptHistory, usePlayground } from './store'

describe('playground store mode isolation', () => {
  beforeEach(() => {
    actions.setMode('agent')
    agentHistory.actions.resetSession()
    scriptHistory.actions.resetSession()
    usePlayground.setState({ displays: [], hoveredRect: null, live: false, liveFrames: {} })
  })

  it('isolates run history across Agent and Script tabs while keeping desktop state shared', () => {
    usePlayground.setState({ live: true })

    agentHistory.actions.beginRun('live')
    const agentCallId = agentHistory.actions.beginCall({ args: [], effect: 'read', hit: 1, line: null, method: 'windows.list', seq: 0, startedAt: 1 })

    actions.setMode('script')
    expect(usePlayground.getState().live).toBe(true)
    expect(usePlayground.getState().calls).toEqual([])

    scriptHistory.actions.beginRun('live')
    const scriptCallId = scriptHistory.actions.beginCall({ args: [], effect: 'input', hit: 1, line: 3, method: 'windows.click', seq: 0, startedAt: 2 })
    expect(usePlayground.getState().calls.map(call => call.id)).toEqual([scriptCallId])

    actions.setMode('agent')
    expect(usePlayground.getState().calls.map(call => call.id)).toEqual([agentCallId])
    expect(usePlayground.getState().live).toBe(true)
  })

  it('writes background execution updates to the inactive mode without clobbering the active tab', () => {
    actions.setMode('script')
    scriptHistory.actions.beginRun('live')
    scriptHistory.actions.addLog({ at: 1, level: 'show', line: 1, seq: 0, values: ['script log'] })

    agentHistory.actions.beginRun('live')
    agentHistory.actions.addLog({ at: 2, level: 'show', line: null, seq: 0, values: ['agent log'] })

    expect(usePlayground.getState().logs.map(entry => entry.values)).toEqual([['script log']])

    actions.setMode('agent')
    expect(usePlayground.getState().logs.map(entry => entry.values)).toEqual([['agent log']])
  })

  it('appends across Agent runs and replaces across Script runs', () => {
    agentHistory.actions.beginRun('live')
    agentHistory.actions.beginCall({ args: [], effect: 'read', hit: 1, line: null, method: 'first', seq: 0, startedAt: 1 })
    agentHistory.actions.beginRun('live')
    agentHistory.actions.beginCall({ args: [], effect: 'read', hit: 1, line: null, method: 'second', seq: 1, startedAt: 2 })
    expect(agentHistory.get().calls.map(call => call.method)).toEqual(['first', 'second'])

    actions.setMode('script')
    scriptHistory.actions.beginRun('live')
    scriptHistory.actions.beginCall({ args: [], effect: 'read', hit: 1, line: 1, method: 'first', seq: 0, startedAt: 1 })
    scriptHistory.actions.beginRun('live')
    scriptHistory.actions.beginCall({ args: [], effect: 'read', hit: 1, line: 1, method: 'second', seq: 0, startedAt: 2 })
    expect(scriptHistory.get().calls.map(call => call.method)).toEqual(['second'])
  })
})
