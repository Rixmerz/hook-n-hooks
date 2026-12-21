import { expect, test } from 'claude-code/testing'

const TOOL = 'mcp__hook-n-hooks__compact'

/** Stand for the engine and for hk: answer every `hk compact ...` the mod runs, keep what it asked. */
function engine(on: Parameters<Parameters<typeof test>[1]>[1], mode: string, ran: string[][]) {
  on('process.run', (_, e) => {
    const argv = (e as unknown as { argv: string[] }).argv
    ran.push(argv)
    const out = argv[3] === 'mode' ? mode : argv[3] === 'request' ? 'ok: the compaction runs when this turn ends' : ''
    return { value: { exitCode: 0, stdout: out, stderr: '', isStdoutTruncated: false, isStderrTruncated: false } }
  })
  on('tool.register', () => ({ value: { tool: TOOL } }))
  on('session.id', () => ({ value: 's1' }))
  on('session.cwd', () => ({ value: '/work' }))
  on('session.info', () => ({ value: { transcriptPath: '/t.jsonl' } }))
}

test('the compact tool stores the request with hk and answers with its numbers', async ($, on) => {
  const ran: string[][] = []
  engine(on, 'agent', ran)
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: '/work', surface: 'terminal', isInteractive: true })
  const result = await $.tool.call({ tool: TOOL, why: 'between tasks', keep: 'decided: sqlite', then: 'write the docs' })
  expect(JSON.stringify(result)).toContain('ok: the compaction runs')
  const request = ran.find(a => a.includes('request'))
  expect(request).toBeDefined()
  for (const part of ['--why', 'between tasks', '--keep', 'decided: sqlite', '--then', 'write the docs', '--transcript', '/t.jsonl']) {
    expect(request).toContain(part)
  }
  // The Stop hook is told the tool exists only once it was registered.
  expect(ran.some(a => a.includes('loaded'))).toBe(true)
})

test('park and its title are handed to hk only when park has text', async ($, on) => {
  const ran: string[][] = []
  engine(on, 'agent', ran)
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: '/work', surface: 'terminal', isInteractive: true })
  await $.tool.call({ tool: TOOL, why: 'other topic', keep: 'this project only', park: 'notes on the trip', park_title: 'trip' })
  const parked = ran.find(a => a.includes('request'))
  for (const part of ['--park', 'notes on the trip', '--park-title', 'trip']) {
    expect(parked).toContain(part)
  }
  ran.length = 0
  await $.tool.call({ tool: TOOL, why: 'x', park: '  ', park_title: 'empty' })
  const bare = ran.find(a => a.includes('request'))
  expect(bare).toBeDefined()
  expect(bare).not.toContain('--park')
  expect(bare).not.toContain('--park-title')
})

test('with mode suggest the tool is never registered nor reported loaded', async ($, on) => {
  const ran: string[][] = []
  engine(on, 'suggest', ran)
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: '/work', surface: 'terminal', isInteractive: true })
  expect(ran.some(a => a.includes('loaded'))).toBe(false)
})

test('the compact tool is served behind the permission check: a refused call stores nothing', async ($, on) => {
  const ran: string[][] = []
  engine(on, 'agent', ran)
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  on('tool.check', { tool: TOOL }, () => ({ decision: 'deny', reason: 'refused by the person' }))
  await $.session.start({ cwd: '/work', surface: 'terminal', isInteractive: true })
  await $.tool.call({ tool: TOOL, why: 'x', keep: 'k' }).catch(() => undefined)
  expect(ran.some(a => a.includes('request'))).toBe(false)
})

test('in a headless session the answer says the compaction needs the session to stay open', async ($, on) => {
  const ran: string[][] = []
  engine(on, 'agent', ran)
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: '/work', surface: null, isInteractive: false })
  const result = await $.tool.call({ tool: TOOL, why: 'x' })
  expect(JSON.stringify(result)).toContain('headless session')
})
