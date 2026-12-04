export const meta = {
  name: 'review-round',
  description: 'One adversarial review round, or the final judge, for a nanoprobe step',
  phases: [
    { title: 'Review', detail: '3 adversarial reviewers', model: 'opus' },
    { title: 'Dedupe', detail: 'merge duplicate issues', model: 'sonnet' },
    { title: 'Judge', detail: 'complete and mergeable?', model: 'opus' },
  ],
}

// args:
//   mode      'round' (default) or 'judge'
//   root      the repository's absolute path
//   step      what the work is, e.g. 'S6 Transport and inspector'
//   work      what to review: the files, how to see the diff, the exit test, what is out of scope
//   context   documents the work must satisfy: plan sections, specs, results (absolute paths)
//   lenses    optional [{key, prompt}], three of them; the defaults are below
//   round, of the round's number and the planned total; from round 2 on, Low issues are not reported
//   since     optional tree id (.claude/workflows/snapshot.sh) taken before the last fixes:
//             the round reviews only the change from it to `upto`
//   upto      the tree id of the work as it is now; required with `since`
//   fixed     issues fixed after earlier rounds, as short lines
//   rejected  issues rejected in earlier rounds, as short lines
//   intended  known and intended differences that are not to be reported
//   history   judge mode: one line per round, e.g. 'round 1: 12 issues, 2 High, all fixed'
//   check     judge mode: the result of the session's `mise run check` (and `mise run dll`) on this tree
// fixed, rejected, intended and history each take a list of strings; a string is a one-item list,
// and a missing value or an empty string is none. Any other type stops the run.

const a = args || {}
const mode = a.mode || 'round'
const list = (title, value) => {
  if (value === undefined || value === null || value === '') return ''
  const items = typeof value === 'string' ? [value] : value
  if (!Array.isArray(items)) throw new Error(`review-round: ${title} expects a string or a list of strings`)
  return items.length ? `\n${title}\n${items.map(x => '- ' + x).join('\n')}\n` : ''
}
if (a.since && !a.upto) throw new Error('review-round: since needs upto')
const SCOPE = a.since && mode !== 'judge'
  ? `\nThis round reviews only the change made since the last round: \`git -C ${a.root} diff ${a.since} ${a.upto}\`. Read other text only to judge that change. Report a problem outside the change only if the change caused it.\n`
  : ''
const BRIEF = `Step under review: ${a.step}. Repository: ${a.root}.
${a.work}${SCOPE}
What the work must satisfy:
${a.context}
You are read-only: do not edit, create or delete any file, and do not run a git command that changes state. Do not run \`mise run check\`, \`mise run dll\`, a cargo build or any other long run: the session runs those.${list('Known and intended differences. Do not report these:', a.intended)}`

if (mode === 'judge') {
  phase('Judge')
  const verdict = await agent(
    `You are the final judge. Decide whether the work can be considered complete and mergeable. ${BRIEF}${list('Review history:', a.history)}${list('Fixed after the last round and not yet re-reviewed. Check these:', a.fixed)}
The session's check result on this tree:
${a.check || '(none given: treat the checks as not run)'}
Do this:
1. Read all of the work and the documents it must satisfy.
2. Judge against the step's exit test and this bar: a remaining defect is blocking only if it would lose or duplicate data, crash DCS, contradict a measured result, breach CLAUDE.md, fail the exit test, or make a later step build on something wrong. A gap that a named later step settles is acceptable. A check that failed or was not run is blocking.
3. Check CLAUDE.md: nothing setup-specific, no secrets, DCS claims tagged, documents in the current state.
Be concrete and brief.`,
    { label: 'judge', phase: 'Judge', model: 'opus', schema: {
      type: 'object',
      properties: {
        mergeable: { type: 'boolean' },
        blocking: { type: 'array', items: { type: 'object', properties: {
          file: { type: 'string' }, where: { type: 'string' }, problem: { type: 'string' }, fix: { type: 'string' } },
          required: ['file', 'where', 'problem', 'fix'] } },
        remarks: { type: 'array', description: 'at most ten non-blocking remarks, most important first', items: { type: 'string' } },
      },
      required: ['mergeable', 'blocking', 'remarks'],
    } })
  return verdict
}

const LENSES = a.lenses || [
  { key: 'conformance', prompt: 'Lens: conformance. Check the work against every document it must satisfy: the plan sections, the specs in spec/ (and spec/transport.golden for anything on the wire), the measured results, and the project rules in CLAUDE.md. Report what the work omits, contradicts or weakens, and what it invents against them.' },
  { key: 'correctness', prompt: 'Lens: correctness. Hunt for bugs: wrong logic, races, crash and restart cases, unchecked input from the other process, undefined behavior in unsafe code, a Lua error that could unwind through a Rust frame, a panic that could escape an entry point, work on the sim thread that is not under the budget. Read the code and the tests.' },
  { key: 'evidence', prompt: 'Lens: tests and evidence. Does each test fail when the thing it checks is broken? Is the exit test met by what is there, or only claimed? Is any result reported without the script, build, platform and date that produced it? Look for missing cases, tests that pass for the wrong reason, and tooling that would accept bad input.' },
]

const later = Number(a.round) > 1
const ISSUE = {
  title: { type: 'string' },
  severity: { type: 'string', enum: later ? ['Medium', 'High'] : ['Low', 'Medium', 'High'] },
  file: { type: 'string' },
  where: { type: 'string', description: 'section, function or line' },
  problem: { type: 'string', description: 'what is wrong, with the evidence' },
  fix: { type: 'string', description: 'the concrete change proposed' },
}
const ISSUE_KEYS = ['title', 'severity', 'file', 'where', 'problem', 'fix']
const round = a.round ? `Round ${a.round}${a.of ? ' of ' + a.of : ''}. ` : ''
const SEVERITY = `High (wrong design, lost or duplicated data, a crash, a contradiction of the plan, a spec or a measured result, or something that blocks a later step), Medium (a gap or ambiguity an implementer would trip on, or an inconsistency)${later ? '. This is a later round: report High and Medium issues only, no wording or style' : ', Low (wording, style, minor omissions)'}`

phase('Review')
const reviews = await parallel(LENSES.map(l => () => agent(
  `You are an adversarial reviewer. ${round}Your job is to find real problems, not to praise. ${BRIEF}
${l.prompt}
${list('Fixed after earlier rounds. Verify the fixes hold, and report one that is wrong or incomplete:', a.fixed)}
Give each issue a severity: ${SEVERITY}. Name the file and the place, quote the evidence, and propose a concrete fix. Do not raise a design preference, or work that belongs to a later step. Do not pad: an empty list is a valid answer.`,
  { label: `review:${l.key}`, phase: 'Review', model: 'opus', schema: {
    type: 'object', properties: { issues: { type: 'array', items: { type: 'object', properties: ISSUE, required: ISSUE_KEYS } } }, required: ['issues'] } })))
const raw = reviews.filter(Boolean).flatMap((r, i) => r.issues.map(x => ({ ...x, lens: LENSES[i].key })))
  .filter(x => !later || x.severity !== 'Low')
log(`${raw.length} raw issues`)
if (!raw.length) return { raw: 0, high: 0, issues: [] }

phase('Dedupe')
const deduped = await agent(
  `Deduplicate this list of review issues. Merge issues that describe the same underlying problem into one: keep the highest severity, the clearest problem statement and the most concrete fix, and name both places if they differ. Do not drop, soften or invent issues, and do not judge whether an issue is right. Number the result from 1.${list('Rejected in earlier rounds. Drop an issue that only repeats one of these:', a.rejected)}
Issues:
${JSON.stringify(raw, null, 1)}`,
  { label: 'dedupe', phase: 'Dedupe', model: 'sonnet', schema: {
    type: 'object', properties: { issues: { type: 'array', items: { type: 'object',
      properties: { id: { type: 'integer' }, ...ISSUE }, required: ['id', ...ISSUE_KEYS] } } }, required: ['issues'] } })
const issues = deduped ? deduped.issues : raw.map((x, i) => ({ id: i + 1, ...x }))
log(`${issues.length} issues after dedupe`)
return { raw: raw.length, high: issues.filter(t => t.severity === 'High').length, issues }
