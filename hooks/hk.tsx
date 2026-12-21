// hk as a Claude Code mod: one tool, `compact`, so the agent can compact itself
// at a moment it chooses, and the glue that runs the compaction once its turn
// is over. Everything else (the numbers, the state, what is kept and put back)
// lives in the `hk` binary; this file only calls it and the engine.
//
// Without mod support in the Claude Code build, this file never loads: the Stop
// hook then tells the person to run /compact instead (it can tell, because
// `hk compact loaded` is only called here, after the tool was registered).
//
// The tool goes through the normal permission check: the person approves or
// allows it by rule like any other tool. Nothing here answers that question,
// which is why the call is served at `tool.run` (behind the check) and not at
// `tool.call`, whose answer skips the check.
import type { EngineInterface, Register } from "claude-code";

const COMPACT = "mcp__hook-n-hooks__compact";
/** How often the mod asks hk whether something is due, while something is. */
const POLL_MS = 5_000;
/** How long a toast with a `/compact` line to paste stays. */
const LINE_MS = 60_000;

/** Appended to the tool's answer in a `-p` or SDK session: with no input left open there is no later. */
const HEADLESS =
  "This is a headless session: the compaction runs only if it stays open after this turn " +
  "(streaming input); a one-shot `claude -p` run ends first and compacts nothing.";

type Ran = { ok: boolean; out: string; err: string };
type Step = {
  action?: "submit" | "continue";
  instructions?: string;
  line?: string;
  text?: string;
  wait?: boolean;
};

// The module's own state: started over on a reload, which is fine for all of it.
let busy = false;
let due = false;
let stepping = false;
let armed = false;
let headless = false;

/** Run `hk <args>` through the plugin's launcher. Never rejects. */
async function hk($: EngineInterface, args: readonly string[]): Promise<Ran> {
  try {
    // `sh` so the POSIX launcher runs wherever there is one; where there is none the call
    // fails, the tool is never registered, and the Stop hook falls back to the person.
    const ran = await $.process.run(
      ["sh", `${$.plugin.root}/bin/hk`, ...args],
      { timeoutMs: 30_000 },
    );
    return {
      ok: ran.exitCode === 0,
      out: ran.stdout.trim(),
      err: ran.stderr.trim(),
    };
  } catch (error) {
    return { ok: false, out: "", err: `hk did not run: ${String(error)}` };
  }
}

function text(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

function ignore(): void {}

/** What hk says is due now that no turn runs: compact with its instructions, or
 * submit the prompt the agent left itself. Never during a turn. */
async function step($: EngineInterface): Promise<void> {
  if (busy || stepping) return;
  stepping = true;
  due = false;
  try {
    const session = await $.session.id();
    const cwd = await $.session.cwd();
    const ran = await hk($, [
      "compact",
      "next",
      "--session",
      session,
      "--cwd",
      cwd,
    ]);
    let next: Step;
    try {
      next = JSON.parse(ran.out) as Step;
    } catch {
      return;
    }
    due = next.wait === true;
    if (next.action === "continue" && next.text) {
      await $.prompt.submit({ text: next.text });
      return;
    }
    if (next.action !== "submit") return;
    due = true; // the compaction ends in a SessionStart hk sees: look again soon
    try {
      // The call `/compact` makes, between turns.
      const result = await $.session.compact({
        instructions: next.instructions ?? "",
      });
      if (result.skip !== undefined)
        $.ui.toast(`hk: the compaction was skipped (${result.skip})`, {
          timeoutMs: LINE_MS,
        });
      return;
    } catch {
      // A headless session has no compaction between turns: run `/compact` as the person would.
    }
    try {
      await $.command.run({
        command: "compact",
        args: next.instructions ?? "",
      });
    } catch {
      if (next.line)
        $.ui.toast(`hk: compact now with: ${next.line}`, {
          timeoutMs: LINE_MS,
        });
    }
  } finally {
    stepping = false;
  }
}

export const register: Register = (on) => {
  on("session.start", async ($, e, next) => {
    const answer = await next(e);
    headless = !e.isInteractive;
    try {
      const cwd = await $.session.cwd();
      if ((await hk($, ["compact", "mode", "--cwd", cwd])).out !== "agent")
        return answer;
      await $.tool.register({
        name: "compact",
        description:
          "Compact this session on your judgment, and leave yourself what you need to go on. Use it " +
          "at a break between tasks, or when the context is large and the conversation's detail is no longer needed; " +
          "not in the middle of work that still needs it. hk also tells you when it sees a good moment, with the " +
          "numbers: the call is yours. It runs when this turn ends, so finish the turn with what the person needs to " +
          "know now. Put in `keep` what must survive the summary: decisions, what the person said word for word, " +
          "dead ends, what is done and what is left; hk puts it back after the compaction, once. Put in `park` what " +
          "the summary should drop but must not be lost (another topic, a long reference): hk stores it for this " +
          "project and lists it at every session start, and `hk park show <id>` brings it back. With nothing of yours " +
          "running, nothing would start your next turn: say in `then` what you go on with, and it reaches you as your " +
          "own prompt once the compaction finished.",
        inputSchema: {
          type: "object",
          properties: {
            why: { type: "string", description: "why now, in one line" },
            keep: {
              type: "string",
              description:
                "what must survive the compaction, in your own words (about 4000 characters at most)",
            },
            then: {
              type: "string",
              description:
                "your prompt to yourself once the compaction finished: the task to continue (about 2000 characters at most)",
            },
            park: {
              type: "string",
              description:
                "context to set aside outside the summary, kept per project until dropped (8000 characters at most)",
            },
            park_title: {
              type: "string",
              description: "a short title for `park`, shown in the list of parked items",
            },
          },
          required: ["why"],
        },
      });
      // Only now does the Stop hook know the agent can be offered the tool.
      await hk($, ["compact", "loaded", "--session", await $.session.id()]);
      armed = true;
      $.clock.every(POLL_MS, () => {
        if (due && !busy) void step($).catch(ignore);
      });
    } catch {
      // The tool is an offer: without it the Stop hook tells the person instead.
    }
    return answer;
  });

  on("turn.start", ($, e, next) => {
    if (e.agentId === undefined) busy = true;
    return next(e);
  });

  on("turn.complete", async ($, e, next) => {
    const answer = await next(e);
    if (e.agentId === undefined) {
      busy = false;
      if (armed) due = true;
    }
    return answer;
  });

  on("tool.run", { tool: COMPACT }, async ($, call) => {
    const e = call as Record<string, unknown>;
    const args = [
      "compact",
      "request",
      "--session",
      await $.session.id(),
      "--cwd",
      await $.session.cwd(),
      "--why",
      text(e.why),
    ];
    if (text(e.keep)) args.push("--keep", text(e.keep));
    if (text(e.then)) args.push("--then", text(e.then));
    if (text(e.park)) args.push("--park", text(e.park));
    if (text(e.park) && text(e.park_title))
      args.push("--park-title", text(e.park_title));
    try {
      const path = (await $.session.info()).transcriptPath;
      if (path) args.push("--transcript", path);
    } catch {
      // The numbers are a courtesy: the request stands without them.
    }
    const ran = await hk($, args);
    if (!ran.ok) return { deny: ran.err || "hk could not take the compaction" };
    due = true;
    return { result: headless ? `${ran.out} ${HEADLESS}` : ran.out };
  }).catch(() => ({ deny: "hk: the compact tool failed inside the mod" }));
};
