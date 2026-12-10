// The ConformU suites of the services conformu.yml's plan job found, all run
// at once, for its Linux and macOS job, except those the job names to run
// last, which start, all at once, once every other suite has ended. Each
// service's command is the one its `[package.metadata.conformu]` gives, which
// cargo-workspace/packages read: a `cargo test` of its conformu_integration
// test. Each suite's output goes to a log of its own, printed once they all
// end, a cancelled or timed-out run included. Conventions:
// docs/skills/ci-logic.md.

import { mkdirSync } from 'node:fs';
import path from 'node:path';

import { fail, io, withoutRunnerVariables } from '../lib/helpers.mjs';
import { replay, runStreams } from '../lib/processes.mjs';

// A service's name names its log file too.
const NAME = /^[A-Za-z0-9_-]+$/;

// A word of a command that no shell would read otherwise: the command runs
// without one, split at its spaces, so a quote, a variable, a glob or an
// operator would not do what the command says.
const WORD = /^[A-Za-z0-9_.,:=+@%/-]+$/;

/** `command`, the command `name`'s table gives, as its program and arguments. */
export function words(name, command) {
  const list = command.split(/[ \t]+/).filter((word) => word !== '');
  if (list.length === 0) throw new Error(`the ConformU command of ${name} is empty`);
  const odd = list.find((word) => !WORD.test(word));
  if (odd !== undefined) {
    throw new Error(
      `the ConformU command of ${name}, ${JSON.stringify(command)}, has ${JSON.stringify(odd)} in it, which a shell would read: ` +
        'conformu-run runs a command without one, as words split at its spaces',
    );
  }
  const [program, ...args] = list;
  return { program, args };
}

/**
 * The services input `text`: a JSON list of `{ name, command }`, as
 * cargo-workspace/packages gives them, as `{ name, program, args }`. Throws for
 * anything else, for an empty list, which would run nothing and pass, and for
 * a name given twice.
 */
export function services(text) {
  let list;
  try {
    list = JSON.parse(text);
  } catch (err) {
    throw new Error(`the services input is not JSON: ${err.message}`);
  }
  if (!Array.isArray(list)) throw new Error('the services input is not a JSON list');
  if (list.length === 0) throw new Error('the services input lists no service');
  const seen = new Set();
  return list.map((service, i) => {
    const { name, command } = service ?? {};
    if (typeof name !== 'string' || !NAME.test(name)) {
      throw new Error(`service ${i + 1} of the services input has no name of letters, digits, _ and -: ${JSON.stringify(service)}`);
    }
    if (typeof command !== 'string') throw new Error(`the service ${name} has no command`);
    if (seen.has(name)) throw new Error(`the services input lists ${name} twice`);
    seen.add(name);
    return { name, ...words(name, command) };
  });
}

/**
 * The last input `text`: the names, separated by spaces, of the services of
 * `list` whose suites run last, as a set. Throws for a name `list` does not
 * have, which would leave a suite meant to run last running with the others,
 * and for a name given twice.
 */
export function lastNames(text, list) {
  const known = new Set(list.map(({ name }) => name));
  const names = new Set();
  for (const name of text.split(/\s+/).filter((word) => word !== '')) {
    if (!known.has(name)) throw new Error(`the last input names ${name}, which the services input does not list`);
    if (names.has(name)) throw new Error(`the last input names ${name} twice`);
    names.add(name);
  }
  return names;
}

/**
 * The action: runs the suite of every service the services input `text`
 * lists at once, in `env` without the runner's variables, as a `run:` step
 * would run them, except the suites the last input `last` names, which start,
 * all at once, once every other suite has ended. Prints each suite's log as a
 * group of its own however the run ends. Fails the step for each suite that
 * failed, by name, or once when `signal` stopped them, and then starts no
 * suite that has not started. Its logs go in `tmp`.
 */
export async function main({ services: text, last = '', env = process.env, tmp, spawn, signal, graceMs }) {
  const list = services(text);
  const lastly = lastNames(last, list);
  const logs = path.join(tmp, 'conformu-logs');
  mkdirSync(logs, { recursive: true });
  const runEnv = withoutRunnerVariables(env);
  const planned = list.map(({ name, program, args }) => ({ name, runs: [{ program, args, env: runEnv }] }));
  const waves = [
    planned.filter(({ name }) => !lastly.has(name)),
    planned.filter(({ name }) => lastly.has(name)),
  ].filter((wave) => wave.length > 0);

  const started = new Set();
  const failed = [];
  let stopped = false;
  try {
    for (const [i, wave] of waves.entries()) {
      const when = i === 0 ? '' : ', now that the others have ended';
      io.stdout(`running ${wave.length} ConformU suites at once${when}: ${wave.map(({ name }) => name).join(', ')}\n`);
      wave.forEach((stream) => started.add(stream));
      const result = await runStreams(wave, { logs, spawn, signal, graceMs });
      failed.push(...result.failed);
      if (result.stopped) {
        stopped = true;
        break;
      }
    }
  } finally {
    await replay(planned.filter((stream) => started.has(stream)), logs, (name) => `ConformU ${name}`);
  }
  if (stopped) {
    fail('the ConformU suites were stopped before they finished');
    return;
  }
  for (const { name } of list) {
    if (failed.includes(name)) fail(`ConformU ${name} failed`);
    else io.stdout(`ConformU ${name} passed\n`);
  }
}
