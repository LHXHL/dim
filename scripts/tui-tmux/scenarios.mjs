import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import {rpc} from './native-rpc.mjs';
import {draftDelivery} from './draft-delivery.mjs';
import {waitUntil} from './harness.mjs';

const ANSWER = 'The fixture answer is deterministic.';

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function quote(value) {
  return `'${String(value).replace(/'/g, "'\\''")}'`;
}

function installUpdateFixture(tui) {
  const prefix = path.join(tui.root, 'prefix');
  const pkg = 'lib/node_modules/dimcode-alpha';
  const payload = `${pkg}/node_modules/dimcode-${process.platform}-${process.arch}/bin/dimcode`;
  const binary = path.join(prefix, payload);
  fs.mkdirSync(path.dirname(binary), {recursive: true});
  fs.copyFileSync(tui.binary, binary, fs.constants.COPYFILE_FICLONE);
  tui.binary = binary;
  fs.mkdirSync(path.join(prefix, 'bin'));
  fs.writeFileSync(path.join(prefix, 'bin/npm'), `#!/bin/sh
set -eu
while [ "$1" != --prefix ]; do shift; done
case "$2" in ${quote(prefix)}/*) ;; *) exit 1 ;; esac
mv ${quote(path.join(tui.root, 'candidate'))}/lib "$2/"
mkdir -p "$2/bin"
ln -s ../${pkg}/launcher "$2/bin/dima"
`, {mode: 0o700});
  return (current) => {
    const next = current.replace(/\d+$/, (n) => String(Number(n) + 1));
    const candidate = path.join(tui.root, 'candidate');
    fs.mkdirSync(path.dirname(path.join(candidate, payload)), {recursive: true});
    fs.copyFileSync(binary, path.join(candidate, payload), fs.constants.COPYFILE_FICLONE);
    const manifest = (version) => JSON.stringify({name: 'dimcode-alpha', version, bin: {dima: 'launcher'}});
    const live = path.join(prefix, pkg, 'package.json');
    fs.writeFileSync(live, manifest(current));
    fs.writeFileSync(path.join(candidate, pkg, 'package.json'), manifest(next));
    const ready = path.join(tui.root, 'start-replacement');
    fs.writeFileSync(path.join(candidate, pkg, 'launcher'), `#!/bin/sh
set -eu
if [ "$1" = --version ]; then echo ${quote(next)}; exit 0; fi
while [ ! -e ${quote(ready)} ]; do sleep 0.05; done
exec ${quote(binary)} "$@"
`, {mode: 0o700});
    return {live, next, ready};
  };
}

function lastMessage(request) {
  return (request.messages ?? []).at(-1) ?? {};
}

function userText(request) {
  const last = lastMessage(request);
  return typeof last.content === 'string' ? last.content : JSON.stringify(last.content ?? '');
}

/// Requests the fixture answered for a real turn: a prompt-suggestion or title
/// request carries no tool declarations, a turn request does.
function turnRequests(model) {
  return model.requests.filter((entry) => (entry.body.tools ?? []).length > 0);
}

function lastTurnText(model) {
  const turn = turnRequests(model).at(-1);
  assert(turn, 'the fixture model answered a turn request');
  return userText(turn.body);
}

async function waitForRequest(model, predicate, {timeout = 20_000, describe = 'a fixture request', after = 0} = {}) {
  const deadline = Date.now() + timeout;
  for (;;) {
    const found = model.requests.find((entry) => entry.index >= after && predicate(entry.body));
    if (found) return found;
    if (Date.now() >= deadline) {
      throw new Error(
        `waited ${timeout}ms for ${describe}; ${model.requests.length} request(s): ${model.requests
          .map((entry) => JSON.stringify(userText(entry.body).slice(0, 40)))
          .join(', ')}`,
      );
    }
    await sleep(100);
  }
}

/// A rejected gesture has no event of its own, so the evidence is the window
/// in which nothing reached the fixture.
async function settleWithout(model, predicate, {timeout = 1500, after = 0} = {}) {
  const matching = () => model.requests.filter((entry) => predicate(entry.body)).length;
  const deadline = Date.now() + timeout;
  for (;;) {
    if (matching() > after) return false;
    if (Date.now() >= deadline) return true;
    await sleep(100);
  }
}

async function exitWith(terminal, expected = 0) {
  terminal.send('/exit');
  for (let attempt = 0; attempt < 3; attempt++) {
    terminal.key('Enter');
    await sleep(100);
    if (terminal.capture().includes('Bye!')) break;
  }
  await terminal.waitFor('Bye!');
  const status = await terminal.waitForExit();
  assert.equal(status.status, expected, `the CLI exits with ${expected}`);
  return status;
}

/// A command selected from the palette can leave the palette restored after
/// the prompt it opened: close it before a test reaches the composer again.
async function closeCommandPalette(terminal) {
  const open = () => terminal.capture().includes('closes at /');
  for (let attempt = 0; attempt < 4 && open(); attempt++) {
    terminal.key('Escape');
    await sleep(50);
  }
  await terminal.waitForAbsent('closes at /');
}

/// The exit path's own output: everything the process wrote after its goodbye
/// panel, so a cursor or screen assertion cannot be satisfied by an earlier
/// frame or an earlier mode switch.
function exitTail(raw) {
  const at = raw.lastIndexOf('Bye!');
  return at === -1 ? '' : raw.slice(at);
}

/// The final hand-back. The restore sequence starts with the status record's
/// clear, so everything after it is the process leaving the terminal, whatever
/// ended the interface.
function restoreTail(raw) {
  const marker = '\u001b]7501;state=clear';
  const at = raw.lastIndexOf(marker);
  return at === -1 ? '' : raw.slice(at);
}

/// The reports written after the newest `state=working`, so a settled wait
/// cannot be satisfied by a report from before the run started.
function afterLastWorking(raw) {
  const marker = 'state=working';
  const at = raw.lastIndexOf(marker);
  return at === -1 ? '' : raw.slice(at + marker.length);
}

/// The notice a TUI of one build shows when the daemon it reached is another
/// build of the same version.
const OTHER_BUILD_NOTICE = 'still using a different build of';

/// Runs as the older build, so the daemon it starts is stamped as that build
/// and reports one Session for the resumes that follow.
function startDaemonAsOlderBuild(tui) {
  return tui
    .runCommandAsync(
      ['--home', tui.home, '--model-config', tui.modelFile, 'exec', '--json', '-p', 'seed'],
      {env: {DIM_TEST_BUILD_ID: 'build-2026-11-16'}},
    )
    .then((output) => {
      const session = output
        .split('\n')
        .map((line) => line.trim())
        .filter(Boolean)
        .map((line) => JSON.parse(line).params?.sessionId)
        .find(Boolean);
      assert(session, `exec named the Session it created: ${output}`);
      return session;
    });
}

/// One TUI mode's view of a kept daemon of another build: the notice and the
/// command that stops it, once on Home and once on a direct resume, and
/// nothing when the stamps match. Returns the matching terminal for the caller
/// to close or extend.
async function otherBuildNotice(tui, {fullscreen = false} = {}) {
  const mode = fullscreen ? ['--fullscreen'] : [];
  // The renderer breaks a long row at its width, inside a word when it must, so
  // the command is compared without the whitespace the break leaves behind.
  const squeeze = (text) => text.replace(/\s+/g, '');
  const command = squeeze(`${tui.binary} --home ${tui.home} daemon stop`);
  const nextStep = (screen) => squeeze(screen).includes(command);
  await tui.setup({respond: () => ({text: ANSWER})});
  const session = await startDaemonAsOlderBuild(tui);

  const home = await tui.launch(mode, {waitForComposer: true, env: {DIM_TEST_BUILD_ID: 'build-2026-11-18'}});
  const screen = await home.waitFor(OTHER_BUILD_NOTICE);
  assert(nextStep(screen), `the notice names the command that switches builds: ${screen}`);
  await exitWith(home);

  const resumed = await tui.launch([...mode, '--resume', session], {
    waitForComposer: true,
    env: {DIM_TEST_BUILD_ID: 'build-2026-11-18'},
  });
  await resumed.waitFor('seed', {history: true, describe: 'the resumed transcript'});
  const resumedScreen = await resumed.waitFor(OTHER_BUILD_NOTICE);
  assert(nextStep(resumedScreen), `a direct resume names the same next step: ${resumedScreen}`);
  await exitWith(resumed);

  const matched = await tui.launch([...mode, '--resume', session], {
    waitForComposer: true,
    env: {DIM_TEST_BUILD_ID: 'build-2026-11-16'},
  });
  await matched.waitFor('seed', {history: true, describe: 'the resumed transcript'});
  assert(
    !matched.capture({history: true}).includes(OTHER_BUILD_NOTICE),
    'a daemon of this same build is reused without a notice',
  );
  return matched;
}

/// A daemon whose build left no stamp cannot be verified by a client that has
/// one: the client says that before any command can surface a missing method.
async function unverifiedBuildNotice(tui) {
  const squeeze = (text) => text.replace(/\s+/g, '');
  tui.stopDaemon();
  await tui.runCommandAsync(
    ['--home', tui.home, '--model-config', tui.modelFile, 'exec', '--json', '-p', 'seed'],
    {env: {DIM_TEST_BUILD_ID: ''}},
  );
  const terminal = await tui.launch([], {
    waitForComposer: true,
    env: {DIM_TEST_BUILD_ID: 'build-2026-11-18'},
  });
  const screen = await terminal.waitFor('could not be verified as this client');
  assert(
    squeeze(screen).includes(squeeze(`${tui.binary} --home ${tui.home} daemon stop`)),
    `the unverified notice names the command that switches builds: ${screen}`,
  );
  await exitWith(terminal);
}

async function checkDeviceDraftDestination(terminal, devicesOverDraft) {
  const switchBack = async () => {
    await devicesOverDraft();
    terminal.key('Home', 'Down', 'Enter');
    await terminal.waitFor('OfficeFixture · Sessions');
    terminal.key('Home', 'Enter');
    await terminal.waitFor('OfficeFixture:');
    await devicesOverDraft();
    terminal.key('Home', 'Enter');
    await terminal.waitForAbsent('OfficeFixture:');
  };
  terminal.send('request fixture approval');
  terminal.key('Enter');
  await terminal.waitFor('Permission required');
  await switchBack();
  await terminal.waitFor('Permission required');
  await terminal.waitFor('echo decision-fixture');
  terminal.key('y');
  await terminal.waitFor('Ran 1 command');

  terminal.send('/branch Side task');
  terminal.key('Enter');
  await terminal.waitFor('Side task');
  terminal.send('/lines');
  terminal.key('Enter');
  await terminal.waitFor('Enter show');
  await terminal.waitFor('Side task');
  terminal.key('Home', 'Down', 'Enter');
  await terminal.waitFor(/⑂.*Side task/);
  terminal.send('Draft for the side task');
  await switchBack();
  await terminal.waitFor(/⑂.*Side task/);
  await terminal.waitFor('Draft for the side task');
  terminal.key('Enter');
  await terminal.waitFor('Side draft delivered');

  terminal.send('Typed before history');
  terminal.key('Home', 'Up');
  await terminal.waitFor('Draft for the side task');
  await switchBack();
  terminal.key('Down');
  await terminal.waitFor('Typed before history');
  terminal.key('C-c');
  await terminal.waitForAbsent('Typed before history');

  terminal.send('/timeline');
  terminal.key('Enter');
  await terminal.waitFor('Timeline');
  terminal.key('b');
  await terminal.waitFor(/new line from .*Side task/);
  terminal.key('C-u');
  terminal.send('Nested task draft');
  await switchBack();
  await terminal.waitFor(/new line from .*Side task/);
  await terminal.waitFor('Nested task draft');
  terminal.key('Enter');
  await terminal.waitForAbsent('new line from');
  terminal.send('/lines');
  terminal.key('Enter');
  await terminal.waitFor('Enter show');
  await terminal.waitFor(/Nested task draft.*[0-9a-f]{8}/);
  terminal.key('Escape');
  await terminal.waitForAbsent('Enter show');
}

const scenarios = [
  {
    name: 'copy_last_assistant_markdown',
    area: 'terminal-modes',
    title: 'Copy exact Markdown from the shown line in scrollback and fullscreen',
    async run(tui) {
      const source = '  # Heading\n\n- [link](https://example.org)  \n\n```js\n  const x = "λ";\n```\n';
      const partial = 'Streaming the new answer';
      const finished = `${partial} slowly to completion.\n`;
      let release;
      await tui.setup({respond: async (request) => {
        if (!request.tools?.length) return {text: 'Fixture'};
        if (lastMessage(request).role === 'tool') return {text: finished, chunkSize: 5, chunkDelayMs: 300};
        if (userText(request).includes('Write the source')) {
          await new Promise((resolve) => { release = resolve; });
          return {
            thinking: 'Private reasoning', text: source, chunkSize: 1, chunkDelayMs: 5,
            toolCalls: [{name: 'exec', arguments: {command: 'echo fixture-tool-output'}}],
          };
        }
        return {text: 'Side answer'};
      }});
      const clipboard = path.join(tui.root, 'clipboard');
      const fakeBin = path.join(tui.root, 'bin');
      fs.mkdirSync(fakeBin);
      fs.writeFileSync(path.join(fakeBin, 'pbcopy'), '#!/bin/sh\n[ ! -f "$CLIPBOARD.fail" ] && cat > "$CLIPBOARD"\n', {mode: 0o755});
      for (const fullscreen of [false, true]) {
        // Both writers stay in the fixture: a file-backed pbcopy and tmux
        // with set-clipboard off and no attached outer terminal.
        const native = process.platform === 'darwin' && !fullscreen;
        const env = {CLIPBOARD: clipboard, PATH: `${fakeBin}:${process.env.PATH}`, SSH_TTY: native ? '' : '/fixture/tty'};
        const terminal = await tui.launch(fullscreen ? ['--fullscreen'] : [], {env, waitForComposer: true});
        const submit = (text) => { terminal.send(text); terminal.key('Enter'); };
        const copy = async (expected) => {
          fs.writeFileSync(clipboard, 'original');
          const at = terminal.raw().length;
          submit('/copy');
          if (native) {
            await waitUntil(() => fs.readFileSync(clipboard, 'utf8') === expected, {describe: 'exact source in fake pbcopy'});
            await terminal.waitFor('Copied the last assistant message as Markdown.');
          } else {
            const bytes = `\x1bPtmux;\x1b\x1b]52;c;${Buffer.from(expected).toString('base64')}\x07\x1b\\`;
            await waitUntil(() => terminal.raw().slice(at).includes(bytes), {describe: 'exact source in a new terminal request'});
            await terminal.waitFor('Copy request sent to terminal.');
          }
        };
        release = undefined;
        fs.writeFileSync(clipboard, 'original');
        submit('Write the source');
        await waitUntil(() => release, {describe: 'first turn waiting for the model'});
        const emptyAt = terminal.raw().length;
        submit('/copy');
        await terminal.waitFor('No assistant message to copy.');
        assert.equal(fs.readFileSync(clipboard, 'utf8'), 'original');
        assert(!terminal.raw().slice(emptyAt).includes('\x1b]52;c;'));
        release();
        await terminal.waitFor('Permission required');
        terminal.key('y');
        await terminal.waitFor('Streaming the');
        await copy(source);
        await terminal.waitFor('to completion.');
        if (native) {
          fs.writeFileSync(`${clipboard}.fail`, '');
          submit('/copy');
          await terminal.waitFor('Could not copy: clipboard unavailable.');
          fs.unlinkSync(`${clipboard}.fail`);
        }
        submit('/branch Copy side');
        await terminal.waitFor('Copy side');
        submit('/lines');
        await terminal.waitFor('Enter show');
        await terminal.waitFor('Copy side');
        terminal.key('Home', 'Down', 'Enter');
        await terminal.waitFor(/⑂.*Copy side/);
        submit('Answer on the side');
        await terminal.waitFor('Side answer');
        await copy('Side answer');
        submit('/lines');
        await terminal.waitFor('Enter show');
        terminal.key('Home', 'Enter');
        await terminal.waitForAbsent('Enter show');
        await copy(finished);
        await exitWith(terminal);
      }
    },
  },
  {
    name: 'earlier_reveals_resumed_history_in_both_modes',
    area: 'terminal-modes',
    title: 'Redraw native scrollback oldest first and reveal the preceding page at the fullscreen join',
    async run(tui) {
      const thought = 'Check the first turn.';
      await tui.setup({respond: (request) => userText(request).includes('history-turn-01')
        ? {thinking: thought, text: ANSWER} : {text: ANSWER}});
      let session;
      for (let turn = 1; turn <= 16; turn++) {
        const output = await tui.runCommandAsync([
          '--home', tui.home, '--model-config', tui.modelFile, 'exec', ...(session ? ['resume', session] : []),
          '--json', '-p', `history-turn-${String(turn).padStart(2, '0')}`,
        ]);
        session ??= output.trim().split('\n').map((line) => JSON.parse(line).params?.sessionId).find(Boolean);
        assert(session, 'all turns belong to one Session');
      }
      const sentinel = 'pre-Dim shell output';
      const warning = 'Clears terminal output from before Dim started';
      for (const fullscreen of [true, false]) {
        const terminal = await tui.launch(['--resume', session, ...(fullscreen ? ['--fullscreen'] : [])], {
          rows: 40,
          command: fullscreen ? undefined : ['/bin/sh', '-c', 'printf "%s" "$0"; exec "$@"',
            sentinel + '\n'.repeat(41), tui.binary, '--home', tui.home, '--model-config', tui.modelFile],
        });
        const initial = await terminal.waitFor(/resumed .* messages/, {history: true});
        assert(initial.includes('history-turn-16') && !initial.includes('history-turn-10'), initial);
        const hint = 'Earlier messages · /earlier';
        assert(initial.includes(hint) && initial.indexOf(hint) < initial.search(/┃ history-turn-/), initial);
        assert.equal(initial.includes(warning), !fullscreen, initial);
        if (!fullscreen) assert(initial.includes(sentinel), initial);
        assert(!/earlier|\/timeline/i.test(initial.slice(initial.indexOf('resumed '))), initial);
        if (fullscreen) {
          terminal.key('Home');
          await terminal.waitFor(hint);
          terminal.key('PPage');
        } else {
          terminal.send('draft stays here');
          terminal.key('C-p');
          await terminal.waitFor('Suggestions');
          terminal.send('earlier');
          terminal.key('Enter');
        }
        if (!fullscreen) {
          const turns = (text) => [...text.matchAll(/┃ history-turn-(\d+)/g)].map((m) => Number(m[1]));
          let oldest = turns(initial)[0];
          while (oldest > 1) {
            const last = String(oldest - 1).padStart(2, '0');
            const page = await terminal.waitFor(new RegExp(`┃ history-turn-${last}[\\s\\S]*┃ history-turn-16[\\s\\S]*draft stays here`), {history: true});
            const first = turns(page)[0];
            assert(!page.includes(sentinel), page);
            assert(first >= 1 && first < oldest, page);
            assert.deepEqual(page.match(/┃ history-turn-\d+|The fixture answer is deterministic\./g),
              Array.from({length: 17 - first}, (_, i) => [`┃ history-turn-${String(first + i).padStart(2, '0')}`, ANSWER]).flat());
            assert.equal(page.includes(hint), first > 1);
            oldest = first;
            terminal.key('C-p');
            await terminal.waitFor('Suggestions');
            terminal.send('earlier');
            terminal.key('Enter');
          }
          const beginning = await terminal.waitFor('Beginning of conversation', {history: true});
          assert.equal(beginning.split(thought).length, 2, beginning);
          assert(!/\x1b\[\?(?:47|1047|1049)h/.test(terminal.raw()), 'no alternate screen');
          terminal.key('Enter');
          const live = await terminal.waitFor(/┃ draft stays here[\s\S]*The fixture answer is deterministic\./, {history: true});
          assert.deepEqual(turns(live), Array.from({length: 16}, (_, i) => i + 1));
          assert.equal(live.split('┃ draft stays here').length, 2);
          await exitWith(terminal);
          continue;
        }
        const join = await terminal.waitFor('history-turn-10');
        assert(!join.includes('history-turn-01'), `the viewport lands at the join: ${join}`);
        terminal.key('Home');
        const oldest = await terminal.waitFor('history-turn-01');
        assert(oldest.includes('Thought for ') && oldest.includes(thought), oldest);
        terminal.key('End');
        const newest = await terminal.waitFor('history-turn-16');
        for (const page of [oldest, join, newest]) {
          const turns = [...page.matchAll(/┃ history-turn-(\d+)/g)].map((m) => Number(m[1]));
          assert(turns.length >= 2 && turns.every((n, i) => !i || n === turns[i - 1] + 1), page);
        }
        terminal.key('Home');
        await terminal.waitFor('history-turn-01');
        terminal.key('PPage');
        await sleep(200);
        assert(!terminal.capture().includes('Beginning of conversation'), terminal.capture());
        terminal.bytes(Buffer.from('\x1b[<64;5;5M'));
        await sleep(200);
        assert(!terminal.capture().includes('Beginning of conversation'), terminal.capture());
        terminal.key('NPage');
        await terminal.waitForAbsent('history-turn-01');
        terminal.send('/earlier');
        terminal.key('Enter');
        await terminal.waitFor('Beginning of conversation');
        await exitWith(terminal);
      }
    },
  },
  {
    name: 'report_generate_save_email_and_survives_navigation',
    area: 'report',
    title: 'The /report panel saves locally, opens an email draft after saving, and survives post-generation navigation',
    async run(tui) {
      await tui.setup({respond: async () => ({text: ANSWER})});
      // Everything the report flow touches stays inside this case's temp
      // workspace: the ZIP lands there, and the email path runs in manual
      // mode so no real mail client is involved.
      const workspace = path.join(tui.root, 'workspace');
      fs.mkdirSync(workspace, {recursive: true});
      const zips = () =>
        fs
          .readdirSync(workspace, {withFileTypes: true})
          .filter((e) => e.isFile() && e.name.startsWith('dim-report-'))
          .map((e) => path.join(workspace, e.name));
      // Closing the result panel via its own Close row (Down clamps at the
      // last row) is deterministic; the composer may recall the /report
      // text, so it is cleared afterwards.
      const closeReport = async () => {
        for (let i = 0; i < 6; i++) terminal.key('Down');
        terminal.key('Enter');
        await waitUntil(() => terminal.capture().includes('Ctrl+J newline'), {
          describe: 'the composer after closing the report panel',
        });
        for (let i = 0; i < 12; i++) terminal.key('BSpace');
      };
      const terminal = await tui.launch([], {
        cwd: workspace,
        env: {DIMCODE_OAUTH_MANUAL: '1'},
        waitForComposer: true,
      });
      const submit = (text) => { terminal.send(text); terminal.key('Enter'); };
      submit('Check the report flow');
      await terminal.waitFor(ANSWER);
      // Pass 1: the email action saves the ZIP and opens the manual
      // details view (no real mail client is launched).
      submit('/report');
      await terminal.waitFor('Create a session report');
      // The plan preparation is asynchronous: wait for the prepared summary
      // before the generate row carries its final label.
      await terminal.waitFor('Includes app version');
      await terminal.waitFor('Save report ZIP locally');
      terminal.key('Down', 'Enter');
      await terminal.waitFor('Sensitive values are redacted');
      for (let i = 0; i < 6; i++) terminal.key('Down');
      terminal.key('Enter');
      await waitUntil(() => zips().length === 1, {describe: 'the email action saving the ZIP'});
      await terminal.waitFor('Email details');
      // The result panel stays operable after generation.
      terminal.key('Escape');
      await terminal.waitFor('Report ready');
      terminal.key('Down', 'Tab', 'Up');
      await terminal.waitFor('Save ZIP');
      await closeReport(terminal);
      // Pass 2: the local save.
      submit('/report');
      // The plan preparation is asynchronous: wait for the prepared summary
      // before the generate row carries its final label.
      await terminal.waitFor('Includes app version');
      await terminal.waitFor('Save report ZIP locally');
      terminal.key('Down', 'Enter');
      await terminal.waitFor('Sensitive values are redacted');
      for (let i = 0; i < 5; i++) terminal.key('Down');
      terminal.key('Enter');
      await waitUntil(() => zips().length === 2, {describe: 'the local-save ZIP'});
      await terminal.waitFor('Report ready');
      terminal.key('Down', 'Tab');
      await terminal.waitFor('Preview ZIP files');
      await closeReport(terminal);
      assert.equal(zips().length, 2);
      // The case teardown recycles the workspace with the report ZIPs.
      await exitWith(terminal);
    },
  },

  {
    name: 'scrollback_streams_and_exits_cleanly',
    area: 'terminal-modes',
    title: 'The default scrollback mode streams an answer and exits into the same transcript',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch([], {waitForComposer: true});

      await terminal.waitFor('Welcome to DIM');
      await terminal.waitFor('⏵⏵ Workspace write');
      const startup = terminal.raw();
      assert(!startup.includes('\u001b[?1049h'), 'scrollback must not take the alternate screen');

      await terminal.sendPrompt('hello fixture');
      await terminal.waitFor(ANSWER);
      await terminal.waitFor('┃ hello fixture');
      assert.equal(lastTurnText(tui.model), 'hello fixture');

      await exitWith(terminal);

      const transcript = terminal.screen({history: true});
      assert(transcript.includes('hello fixture'), 'the scrollback keeps the message');
      assert(transcript.includes(ANSWER), 'the scrollback keeps the answer');

      const raw = terminal.raw();
      assert(!raw.includes('\u001b[?1049h'), 'a scrollback run never enters the alternate screen');
      const tail = exitTail(raw);
      assert(tail.includes('\u001b[?25h'), 'the cursor is shown again on exit');
      assert(tail.includes('state=clear'), 'leaving clears the status record');
      assert(raw.includes('\u001b]7501;state=working'), 'a run reports working through OSC 7501');
    },
  },
  {
    name: 'fullscreen_switches_screens_and_restores_the_terminal',
    area: 'terminal-modes',
    title: 'Fullscreen enters and leaves the alternate screen with a balanced keyboard protocol',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch(['--fullscreen'], {waitForComposer: true});

      await terminal.waitForRaw((raw) => raw.includes('\u001b[?1049h'), {describe: 'the alternate screen'});
      await terminal.waitFor('Welcome to DIM');

      await terminal.sendPrompt('hello fullscreen');
      await terminal.waitFor(ANSWER);

      await terminal.send('/tui');
      terminal.key('Enter');
      await terminal.waitForRaw((raw) => raw.includes('\u001b[?1049l'), {describe: 'the caller screen'});
      await terminal.untilComposer();
      assert(
        terminal.raw().indexOf('\u001b[?1049l') > terminal.raw().indexOf('\u001b[?1049h'),
        'leaving fullscreen returns to the caller screen',
      );

      await terminal.send('/tui');
      terminal.key('Enter');
      await terminal.waitForRaw((raw) => (raw.match(/\u001b\[\?1049h/g) ?? []).length >= 2, {
        describe: 'fullscreen again',
      });
      await terminal.untilComposer();

      await exitWith(terminal);

      const raw = terminal.raw();
      // tmux answers the kitty probe on the outer terminal's behalf without
      // negotiating it, so the app keeps xterm's ModifyOtherKeys: the enable
      // and reset pair must appear, and must balance.
      const enables = (raw.match(/\u001b\[>4;2m/g) ?? []).length;
      const resets = (raw.match(/\u001b\[>4;0m/g) ?? []).length;
      assert(enables > 0, 'the multiplexer kept ModifyOtherKeys enabled');
      assert.equal(resets, enables, `every ModifyOtherKeys enable is reset (${enables} enables, ${resets} resets)`);
      assert(!raw.includes('\u001b[>5u'), 'tmux does not negotiate the kitty protocol');
      assert(restoreTail(raw).includes('\u001b[?25h'), 'the cursor is restored on exit');
      assert(
        raw.lastIndexOf('\u001b[?1049l') > raw.lastIndexOf('\u001b[?1049h'),
        'the last screen switch leaves the alternate screen',
      );
    },
  },
  {
    name: 'fullscreen_tool_body_click_collapses_only_its_node',
    area: 'terminal-modes',
    title: 'In fullscreen, clicking an expanded tool output row collapses only that call, cancels on drag/double-click/paste/resize, and keeps the collapsed header in view when scrolled',
    async run(tui) {
      const reply = [
        'First reply paragraph.',
        'Second reply paragraph.',
        'Third reply paragraph.',
        'Fourth reply paragraph.',
        'Fifth reply paragraph.',
      ].join('\n\n');
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          if (lastMessage(request).role === 'tool') return {text: reply};
          return {toolCalls: [{name: 'exec', arguments: {command: 'seq 1 15'}}]};
        },
      });
      const terminal = await tui.launch(['--fullscreen'], {waitForComposer: true});
      const cellOf = (needle, text = needle) => {
        const lines = terminal.capture({join: false}).split('\n');
        const index = lines.findIndex((line) => (needle instanceof RegExp ? needle.test(line) : line.includes(needle)));
        assert(index !== -1, `pane missing ${needle}\n${lines.join('\n')}`);
        const col = lines[index].indexOf(text);
        assert(col !== -1, `row ${index + 1} missing ${text}: ${lines[index]}`);
        return {col: col + 1, row: index + 1};
      };
      const mouse = (button, col, row, release = false) =>
        terminal.bytes(Buffer.from(`\u001b[<${button};${col};${row}${release ? 'm' : 'M'}`, 'utf8'));
      const click = ({col, row}) => {
        mouse(0, col, row, false);
        mouse(0, col, row, true);
      };

      terminal.send('count to fifteen');
      terminal.key('Enter');
      await terminal.waitFor('Permission required');
      terminal.key('y');
      await terminal.waitFor('Fifth reply paragraph.');
      await terminal.waitFor('▸ ✓ Ran 1 command');
      await terminal.untilComposer();

      click(cellOf('▸ ✓ Ran 1 command', 'Ran 1 command'));
      await terminal.waitFor('▾ ✓ Ran 1 command');
      await terminal.waitFor('▸ $ seq 1 15');

      const outputRow = (n) => new RegExp(`^ {4,}${n}(?:\\s*[\\u2502\\u2503])?\\s*$`, 'm');
      click(cellOf('▸ $ seq 1 15', 'seq 1 15'));
      await terminal.waitFor('▾ $ seq 1 15');
      await terminal.waitFor(outputRow(5), {describe: 'expanded seq output row 5'});

      const five = cellOf(outputRow(5), '5');
      mouse(0, five.col, five.row, false);
      mouse(32, five.col + 2, five.row, false);
      mouse(0, five.col + 2, five.row, true);
      await sleep(550);
      assert(terminal.capture().includes('▾ $ seq 1 15'), 'dragging across tool output does not collapse the call');
      terminal.key('Escape');

      click(five);
      await sleep(60);
      click(five);
      await sleep(550);
      assert(terminal.capture().includes('▾ $ seq 1 15'), 'double-clicking tool output does not collapse the call');
      terminal.key('Escape');

      click(five);
      await sleep(60);
      terminal.paste('pasted draft');
      await terminal.waitFor('pasted draft', {describe: 'bracketed paste enters the composer'});
      await sleep(550);
      assert(terminal.capture().includes('▾ $ seq 1 15'), 'pasting after release cancels the pending collapse');
      terminal.key('C-c');
      await terminal.waitForAbsent('pasted draft');

      click(cellOf(outputRow(5), '5'));
      await sleep(320);
      terminal.resize(92, 14);
      await sleep(550);

      // Start at the bottom of the 92x14 pane and scroll up until output row 5
      // is visible while the owning `$ seq 1 15` header sits above the
      // viewport (also proving the near-deadline resize cancelled collapse).
      terminal.key('End');
      await terminal.waitFor('Fifth reply paragraph.', {describe: 'scrolled to bottom of 92x14 pane'});
      for (let step = 0; step < 30; step += 1) {
        const view = terminal.capture({join: false});
        if (outputRow(5).test(view) && !view.includes('$ seq 1 15')) break;
        mouse(64, 10, 4, false);
        await sleep(80);
      }
      const beforeCollapse = terminal.capture({join: false});
      assert(outputRow(5).test(beforeCollapse), `expanded row 5 visible in 92x14 pane after resize:\n${beforeCollapse}`);
      assert(!beforeCollapse.includes('$ seq 1 15'), `header scrolled above 92x14 pane:\n${beforeCollapse}`);

      click(cellOf(outputRow(5), '5'));
      await terminal.waitFor('▸ $ seq 1 15', {describe: 'collapsed tool header re-anchored in view'});
      const after = terminal.capture({join: false});
      assert(after.includes('First reply paragraph.'), `first reply paragraph stays visible:\n${after}`);
      assert(!outputRow(5).test(after), `tool output is hidden after collapse:\n${after}`);

      await exitWith(terminal);
    },
  },
  {
    name: 'resize_rewraps_history_without_losing_rows',
    area: 'terminal-modes',
    title: 'Resizing rewraps a long message and its answer in place',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const marker = 'resize-marker-0123456789';
      const prompt = `${marker} ${'the quick brown fox wraps '.repeat(4)}end-of-prompt`;
      const terminal = await tui.launch([], {waitForComposer: true});
      await terminal.sendPrompt(prompt);
      await terminal.waitFor(ANSWER);

      for (const [cols, rows] of [[60, 18], [140, 40]]) {
        await terminal.resizeTo(cols, rows);
        const transcript = terminal.screen({history: true});
        // The interface wraps at a cell, so a long message continues on the next
        // row behind its own prefix; joining the rows recovers the text.
        const unwrapped = transcript
          .split('\n')
          .map((row) => row.replace(/^\s*┃\s?/, ''))
          .join('');
        assert(unwrapped.includes(marker), `${cols}x${rows} keeps the message`);
        assert(unwrapped.includes('end-of-prompt'), `${cols}x${rows} keeps the message tail`);
        assert(transcript.includes(ANSWER), `${cols}x${rows} keeps the answer`);
        const visible = terminal.capture({join: false});
        const width = Math.max(0, ...visible.split('\n').map((line) => line.length));
        assert(width <= cols, `no visible row is wider than ${cols} columns (widest ${width})`);
        assert(width > cols - 10, `${cols}x${rows} repainted at the new width (widest ${width})`);
      }

      await exitWith(terminal);
    },
  },
  {
    name: 'resize_during_a_stream_rewraps_and_finishes',
    area: 'terminal-modes',
    title: 'Resizing while the answer streams rewraps the live output and the run still finishes',
    async run(tui) {
      const marker = 'stream-marker-0123456789';
      const tail = 'STREAM-END';
      const answer = `${marker} ${'streaming words keep arriving '.repeat(20)}${tail}`;
      await tui.setup({
        respond: (request) =>
          (request.tools ?? []).length > 0 && userText(request).includes('resize-stream')
            ? {text: answer, chunkSize: 6, chunkDelayMs: 90}
            : {text: ANSWER},
      });
      const terminal = await tui.launch([], {waitForComposer: true});
      await terminal.sendPrompt('resize-stream please');
      await terminal.waitFor('working…');
      await terminal.waitFor('stream-marker', {describe: 'the streamed answer'});

      const painted = await terminal.resizeTo(60, 18, {
        expectComposer: false,
        stable: false,
        until: (text) => text.includes('stream-marker'),
      });
      const visible = terminal.capture({join: false});
      const widest = Math.max(0, ...visible.split('\n').map((line) => line.length));
      assert(widest > 50 && widest <= 60, `the live stream was repainted at 60 columns (widest ${widest})`);
      assert(painted.includes('stream-marker'), 'the streamed text survived the resize');

      await terminal.waitFor(tail, {timeout: 30_000});
      const unwrapped = terminal
        .screen({history: true})
        .split('\n')
        .map((row) => row.replace(/^\s*[┃│]\s?/, ''))
        .join('');
      assert(unwrapped.includes(marker), 'the whole streamed message is kept');
      assert(unwrapped.includes(tail), 'the stream finished after the resize');
      await exitWith(terminal);
    },
  },
  {
    name: 'fullscreen_thinking_streams_styled_and_collapses',
    area: 'terminal-modes',
    title: 'Fullscreen expanded reasoning renders styled markdown and the header click collapses it',
    async run(tui) {
      const steps = [
        'StepA1: inspect **the lock** before waiting',
        'StepA2: move the `guard` outside the await',
      ];
      const thinking = `${steps.join('\n\n')}\n\n\`\`\`rust\nlet fence_row = true;\n\`\`\`\n\nTHINKING-TAIL`;
      const answer = 'The answer arrives after the reasoning.';
      await tui.setup({
        config: {tuiThinkingDetailsExpanded: true},
        respond: (request) =>
          (request.tools ?? []).length > 0
            ? {thinking, text: answer, chunkSize: 4, chunkDelayMs: 60}
            : {text: ANSWER},
      });
      const terminal = await tui.launch(['--fullscreen'], {cols: 70, rows: 30, waitForComposer: true});
      terminal.send('stream styled reasoning please');
      terminal.key('Enter');
      await terminal.waitFor(answer, {describe: 'the answer after the reasoning'});

      // Styling is escape sequences, which plain captures drop: read the
      // raw terminal output the tap recorded. SGR 1 (bold) must wrap the
      // emphasized span, and the fence body carries its code indentation.
      const raw = terminal.raw();
      assert(/\x1b\[1m/.test(raw), 'the reasoning keeps bold styling in the terminal output');
      const transcript = terminal.capture({history: true});
      assert(!transcript.includes('**the lock**'), 'the markup itself never shows');
      assert(!transcript.includes('`guard`'), 'the inline-code markup never shows');
      assert(/ {4}let fence_row = true;/.test(transcript), `the fence body keeps its code indentation:\n${transcript}`);
      assert(transcript.includes('THINKING-TAIL'), `the reasoning tail survives settling:\n${transcript}`);

      // Click the settled thought's header: the expanded rows collapse.
      const screen = await terminal.waitFor('Thought for', {describe: 'the settled thought header'});
      const lines = screen.split('\n');
      const index = lines.findIndex((line) => line.includes('Thought for'));
      assert(index >= 0, 'the header is on a capturable screen row');
      const header = {row: index + 1, column: lines[index].indexOf('Thought') + 2};
      terminal.bytes(Buffer.from(`\x1b[<0;${header.column};${header.row}M`));
      terminal.bytes(Buffer.from(`\x1b[<0;${header.column};${header.row}m`));
      await terminal.waitForAbsent('THINKING-TAIL');
      assert(!terminal.capture({history: true}).includes('THINKING-TAIL'), 'the click collapses the reasoning body');
      assert(terminal.capture({history: true}).includes('Thought for'), 'the header survives collapsing');
      await exitWith(terminal);
    },
  },
  {
    name: 'resize_during_thinking_rewraps_multiline_history',
    area: 'terminal-modes',
    title: 'Resizing while expanded reasoning streams keeps every history row and still answers',
    async run(tui) {
      const userLines = ['first user line', 'second user line', 'last user line'];
      const thoughts = [
        'First thought: keep every history row',
        'Second thought: rewrap the reasoning',
        'Third thought: settle into the answer',
      ];
      const thinking = `${thoughts.join('\n\n')}\n\n${'checking the resize barrier '.repeat(16)}REASONING-END`;
      const answer = 'The answer arrives after the reasoning.';
      await tui.setup({
        config: {tuiThinkingDetailsExpanded: true},
        respond: (request) =>
          (request.tools ?? []).length > 0
            ? {thinking, text: answer, chunkSize: 4, chunkDelayMs: 60}
            : {text: ANSWER},
      });
      const terminal = await tui.launch([], {waitForComposer: true});
      terminal.send(userLines[0]);
      terminal.key('C-j');
      terminal.send(userLines[1]);
      terminal.key('C-j');
      terminal.send(userLines[2]);
      terminal.key('Enter');
      await terminal.waitFor('First thought', {history: true, describe: 'the streamed reasoning'});
      await terminal.waitFor('checking the resize barrier', {history: true, describe: 'the reasoning body'});
      const unwrap = (text) =>
        text
          .split('\n')
          .map((row) => row.replace(/^\s*[┃│]\s?/, ''))
          .join('');

      for (const [cols, rows] of [[100, 24], [60, 24], [120, 40], [45, 18], [100, 36]]) {
        const painted = await terminal.resizeTo(cols, rows, {
          stable: false,
          until: (text) => [...userLines, ...thoughts].every((line) => unwrap(text).includes(line)),
        });
        assert(painted.includes('Ask anything...'), `${cols}x${rows} keeps the composer`);
        const unwrapped = unwrap(painted);
        for (const line of userLines) {
          assert(unwrapped.includes(line), `${cols}x${rows} keeps ${line}`);
        }
        for (const thought of thoughts) {
          assert(unwrapped.includes(thought), `${cols}x${rows} keeps ${thought}`);
        }
      }

      await terminal.waitFor(answer, {timeout: 30_000, describe: 'the answer after the reasoning'});
      const settled = terminal.screen({history: true});
      assert(settled.includes('Thought'), 'the reasoning settled into a thought row');
      for (const thought of thoughts) {
        assert(settled.includes(thought), `the settled transcript keeps ${thought}`);
      }
      assert.equal(
        lastTurnText(tui.model),
        userLines.join('\n'),
        'the model received the multiline prompt once',
      );
      await exitWith(terminal);
    },
  },
  {
    name: 'resize_during_thinking_renders_markdown_without_markup',
    area: 'terminal-modes',
    title: 'Streaming reasoning renders Markdown rows without markup and keeps them across resizes',
    async run(tui) {
      const steps = [
        'Step01: inspect **the lock** before waiting',
        'Step02: move the `guard` outside the await',
        'Step03: settle into the answer',
      ];
      const thinking = `${steps.join('\n\n')}\n\n- one item\n- two items\n\nTHINKING-TAIL`;
      const answer = 'The answer arrives after the reasoning.';
      await tui.setup({
        config: {tuiThinkingDetailsExpanded: true},
        respond: (request) =>
          (request.tools ?? []).length > 0
            ? {thinking, text: answer, chunkSize: 4, chunkDelayMs: 60}
            : {text: ANSWER},
      });
      const terminal = await tui.launch([], {waitForComposer: true});
      terminal.send('stream markdown please');
      terminal.key('Enter');
      await terminal.waitFor('Step01', {history: true, describe: 'the streamed markdown reasoning'});
      await terminal.waitFor('THINKING-TAIL', {history: true, describe: 'the reasoning tail'});
      const unwrap = (text) =>
        text
          .split('\n')
          .map((row) => row.replace(/^\s*[┃│]\s?/, ''))
          .join('');

      for (const [cols, rows] of [[100, 24], [60, 24], [110, 36]]) {
        const painted = await terminal.resizeTo(cols, rows, {
          stable: false,
          until: (text) => steps.every((line) => unwrap(text).includes(line.replaceAll('**', '').replaceAll('`', ''))),
        });
        const unwrapped = unwrap(painted);
        for (const step of steps) {
          const plain = step.replaceAll('**', '').replaceAll('`', '');
          assert(unwrapped.includes(plain), `${cols}x${rows} keeps ${plain}`);
        }
        assert(!unwrapped.includes('**the lock**'), `${cols}x${rows} drops the emphasis markup`);
        assert(!unwrapped.includes('`guard`'), `${cols}x${rows} drops the inline code markup`);
      }

      await terminal.waitFor(answer, {describe: 'the answer after the reasoning'});
      const settled = terminal.screen({history: true});
      for (const step of steps) {
        const plain = step.replaceAll('**', '').replaceAll('`', '');
        const occurrences = settled.split(plain).length - 1;
        assert.equal(occurrences, 1, `the settled transcript keeps ${plain} exactly once`);
      }
      assert(!settled.includes('**the lock**'), 'the settled transcript drops the emphasis markup');
      await exitWith(terminal);
    },
  },
  {
    name: 'composer_caret_tracks_a_full_final_row',
    area: 'composer',
    title: 'An exactly full ASCII or Han row keeps the scrolled caret at the insertion point',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      for (const [cols, rows, width] of [[28, 18, 20], [80, 24, 72]]) {
        for (const ending of ['ZZ', '界']) {
          const terminal = await tui.launch(['--fullscreen'], {cols, rows, waitForComposer: true});
          const prefix = Array.from({length: 9}, (_, i) => String(i).repeat(width)).join('\n') + '\n';
          const final = 'BND' + 'Z'.repeat(width - 5) + ending;
          const draft = prefix + final;
          for (const [index, line] of draft.split('\n').entries()) {
            if (index) terminal.key('C-j');
            terminal.paste(line);
          }
          await terminal.waitFor(final);
          const cursor = () => tui.tmuxRun(['display-message', '-p', '-t', terminal.session, '#{cursor_x},#{cursor_y}']).trim().split(',').map(Number);
          terminal.key('Left');
          await sleep(150);
          const before = cursor();
          terminal.key('Right');
          await sleep(150);
          const after = cursor();
          assert.deepEqual(after, [3, before[1] + 1], `end caret must occupy the next row: ${before} -> ${after}\n${terminal.capture()}`);
          terminal.key('BSpace');
          await sleep(150);
          const beforeFullRow = tui.model.requests.length;
          terminal.key('Enter');
          await waitForRequest(tui.model, (request) => userText(request) === draft.slice(0, -1), {after: beforeFullRow});
          await terminal.waitFor('deterministic.');
          terminal.paste('0123456789\nab界cd\n0123456789');
          await terminal.waitFor('ab界cd');
          terminal.key('Home', 'Right', 'Right', 'Right');
          await sleep(150);
          const bottom = cursor();
          terminal.key('Up');
          await sleep(150);
          assert.deepEqual(cursor(), [bottom[0] - 1, bottom[1] - 1]);
          terminal.key('Right');
          await sleep(150);
          assert.deepEqual(cursor(), [bottom[0] + 1, bottom[1] - 1]);
          terminal.key('Left');
          await sleep(150);
          assert.deepEqual(cursor(), [bottom[0] - 1, bottom[1] - 1]);
          terminal.key('Down');
          await sleep(150);
          assert.deepEqual(cursor(), [bottom[0] - 1, bottom[1]]);
          terminal.key('Right', 'Up', 'Up');
          await sleep(150);
          assert.deepEqual(cursor(), [bottom[0], bottom[1] - 2]);
          terminal.key('Down', 'Down');
          await sleep(150);
          assert.deepEqual(cursor(), bottom);
          terminal.send('X');
          const beforeMixed = tui.model.requests.length;
          terminal.key('Enter');
          await waitForRequest(tui.model, (request) => userText(request) === '0123456789\nab界cd\n012X3456789', {after: beforeMixed});
          await terminal.waitFor('deterministic.');
          terminal.send('/exit');
          terminal.key('Enter');
          assert.equal((await terminal.waitForExit()).status, 0);
        }
      }
    },
  },
  {
    name: 'fullscreen_composer_click_places_the_cursor',
    area: 'composer',
    title: 'Clicking an editable cell inserts there in single-line and scrolled, wrapped drafts',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch(['--fullscreen'], {cols: 28, rows: 18, waitForComposer: true});
      const cellOf = async (text, cellOffset) => {
        await terminal.waitFor(text);
        const lines = terminal.capture({join: false}).split('\n');
        const row = lines.findIndex((line) => line.includes(text));
        assert(row >= 0, lines.join('\n'));
        return {column: lines[row].indexOf(text) + cellOffset + 1, row: row + 1};
      };
      const mouse = (button, {column, row}, release = false) =>
        terminal.bytes(Buffer.from(`\x1b[<${button};${column};${row}${release ? 'm' : 'M'}`));
      const click = (cell) => {
        mouse(0, cell);
        mouse(0, cell, true);
      };

      terminal.send('abcdef');
      click(await cellOf('abcdef', 2));
      terminal.send('X');
      const first = await cellOf('abXcdef', 0);
      const second = {...first, column: first.column + 1};

      mouse(0, first);
      mouse(0, second, true);
      terminal.send('1');
      await terminal.waitFor('abX1cdef');

      mouse(0, first);
      mouse(32, second);
      mouse(0, first, true);
      terminal.send('2');
      await terminal.waitFor('abX12cdef');

      mouse(0, first);
      terminal.send('3');
      mouse(0, first, true);
      terminal.send('4');
      await terminal.waitFor('abX1234cdef');

      terminal.key('End', 'C-j');
      terminal.paste('pad '.repeat(45) + '中界tail');
      click(await cellOf('中界tail', 2));
      assert(!terminal.capture().includes('abX1234cdef'), 'the first draft line has scrolled out of view');
      terminal.send('Y');
      await terminal.waitFor('中Y界tail');
    },
  },
  {
    name: 'scrollback_keeps_native_mouse_with_a_draft',
    area: 'composer',
    title: 'Scrollback leaves the wheel and drag selection to tmux with an empty composer and with an unsent draft',
    async run(tui) {
      const markers = Array.from({length: 60}, (_, i) => `history-marker-${String(i).padStart(2, '0')}`);
      await tui.setup({respond: () => ({text: markers.join('\n\n')})});
      const terminal = await tui.launch(['--scrollback'], {waitForComposer: true, cols: 70, rows: 24});
      tui.tmuxRun(['set-option', '-g', 'mouse', 'on']);
      terminal.send('fill history');
      terminal.key('Enter');
      await terminal.waitFor('history-marker-59');
      const draft = 'keep this unsent draft';
      const display = (format) => tui.tmuxRun(['display-message', '-p', '-t', terminal.session, format]).trim();
      const client = terminal.attachClient();
      try {
        await waitUntil(() => display('#{client_width}') !== '', {describe: 'the tmux client attached'});
        const requests = turnRequests(tui.model).length;
        for (const withDraft of [false, true]) {
          if (withDraft) {
            terminal.send(draft);
            await terminal.waitFor(draft);
          }
          const label = withDraft ? 'unsent draft' : 'empty composer';
          assert.equal(display('#{mouse_any_flag}'), '0', `${label}: scrollback does not request mouse reporting`);
          client.write('\x1b[<64;5;5M'.repeat(3));
          await waitUntil(() => Number(display('#{scroll_position}') || 0) > 0, {describe: `${label}: the wheel moved tmux history`});
          terminal.key('q');
          await waitUntil(() => display('#{pane_in_mode}') === '0', {describe: `${label}: back to the live view`});
          tui.tmuxRun(['delete-buffer'], {allowFailure: true});
          const rows = terminal.capture({join: false}).split('\n');
          const row = rows.findIndex((line) => line.includes('history-marker-'));
          assert(row >= 0, `${label}: a marker is on screen\n${rows.join('\n')}`);
          const column = rows[row].indexOf('history-marker-');
          const marker = rows[row].slice(column, column + 'history-marker-00'.length);
          const press = `\x1b[<0;${column + 1};${row + 1}M`;
          const drag = `\x1b[<32;${column + marker.length + 1};${row + 1}M`;
          const release = `\x1b[<0;${column + marker.length + 1};${row + 1}m`;
          for (const report of [press, drag, release]) {
            client.write(report);
            await new Promise((resolve) => setTimeout(resolve, 100));
          }
          await waitUntil(
            () => tui.tmuxRun(['show-buffer'], {allowFailure: true}).includes(marker),
            {describe: `${label}: dragging copied ${marker}`},
          );
          assert.equal(turnRequests(tui.model).length, requests, `${label}: no model request during the gestures`);
        }
        await terminal.waitFor(draft);
        terminal.key('Enter');
        await waitForRequest(tui.model, (request) => userText(request) === draft);
      } finally {
        client.close();
      }
      await exitWith(terminal);
    },
  },
  {
    name: 'fullscreen_composer_click_with_activity_chips',
    area: 'composer',
    title: 'Clicking a wrapped draft uses the visible textarea in a short pane with background work',
    async run(tui) {
      const tasks = ['A', 'B', 'C'];
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          if (lastMessage(request).role === 'tool') return {text: 'Started the composer tasks.'};
          return {
            toolCalls: tasks.map((name) => ({
              name: 'exec',
              arguments: {
                command: `sleep 60; echo composer-task-${name}`,
                runInBackground: true,
                title: `Composer task ${name}`,
              },
            })),
          };
        },
      });
      const terminal = await tui.launch(['--fullscreen'], {cols: 80, rows: 24, waitForComposer: true});
      terminal.send('start three composer tasks');
      terminal.key('Enter');
      const pending = new Set(tasks);
      while (pending.size > 0) {
        const command = new RegExp(`composer-task-([${[...pending].join('')}])`);
        const screen = await terminal.waitFor(new RegExp(`Permission required[\\s\\S]*${command.source}`));
        pending.delete(screen.slice(screen.lastIndexOf('Permission required')).match(command)[1]);
        terminal.key('y');
      }
      await terminal.waitFor(' 3 tasks');
      terminal.resize(54, 10);

      const wrappedRowWidth = 47;
      terminal.paste([
        'first'.padEnd(wrappedRowWidth, '1'),
        'target'.padEnd(wrappedRowWidth, '2'),
        'third'.padEnd(wrappedRowWidth, '3'),
        'fourth'.padEnd(wrappedRowWidth, '4'),
        'tail',
      ].join(''));
      await terminal.waitFor('target222');
      const lines = terminal.capture({join: false}).split('\n');
      const row = lines.findIndex((line) => line.includes('target222'));
      assert(row >= 0 && lines[row + 3]?.includes('tail'), lines.join('\n'));
      assert(!lines.some((line) => line.includes('first111')), lines.join('\n'));
      const column = lines[row].indexOf('target') + 3;
      const report = `\x1b[<0;${column};${row + 1}`;
      terminal.bytes(Buffer.from(`${report}M${report}m`));
      terminal.send('X');
      await terminal.waitFor('taXrget');
    },
  },
  {
    name: 'composer_edits_multiline_and_stores_a_large_paste',
    area: 'composer',
    title: 'The composer edits a newline draft and stores a multi-line paste as an attachment',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch([], {waitForComposer: true});

      terminal.send('first line');
      terminal.key('C-j');
      terminal.send('second line');
      await terminal.waitFor('second line');
      for (let index = 0; index < 5; index += 1) terminal.key('BSpace');
      terminal.send('END');
      await terminal.waitFor('secondEND');
      terminal.key('Enter');
      await terminal.untilComposer();
      await terminal.waitFor(ANSWER);
      assert.equal(lastTurnText(tui.model), 'first line\nsecondEND');

      const pasted = ['alpha', 'beta', 'gamma', 'delta', 'epsilon'].join('\n');
      terminal.paste(pasted);
      await terminal.waitFor('[... 5 lines]');
      terminal.key('Enter');
      await terminal.untilComposer();
      await terminal.waitFor('[Pasted text:', {history: true});
      const sent = await waitForRequest(
        tui.model,
        (request) => (request.tools ?? []).length > 0 && userText(request).includes('[Pasted text:'),
        {describe: 'the stored paste in a turn request'},
      );
      assert(!userText(sent.body).includes('epsilon'), 'a stored paste is not inlined into the prompt');

      await exitWith(terminal);
    },
  },
  {
    name: 'remote_attachment_draft_survives_refusal_and_uncertain_delivery',
    area: 'composer',
    title: 'Recover confirmed attachments and reconcile a lost submission receipt on the original line',
    run: draftDelivery,
  },
  {
    name: 'remote_draft_uploads_local_bytes_and_mentions_target_files',
    requiresSharing: true,
    area: 'composer',
    title: 'Both terminal layouts send dragged bytes and choose mentions on the selected computer',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const env = tui.environment({DIMCODE_SHARING_LISTEN: '127.0.0.1:0'});
      const targetHome = path.join(tui.root, 'receiver');
      const project = fs.realpathSync(path.join(tui.root, 'workspace'));
      const name = 'notes.txt';
      const source = path.join(tui.root, name);
      fs.writeFileSync(source, 'keyboard-side notes');
      fs.writeFileSync(path.join(project, name), 'workspace-side notes');
      const server = (...args) => execFileSync(tui.binary, ['--home', targetHome, ...args],
        {env, cwd: project, encoding: 'utf8', timeout: 20000});
      const {addresses: [address]} = JSON.parse(server('share', 'enable'));
      const {code} = JSON.parse(server('share', 'pair-code'));
      try {
        server('share', 'rename', 'ReviewOffice');
        const owner = await rpc(path.join(targetHome, 'rust', 'daemon.sock'));
        const providerId = '018ec73f-4d19-7f61-bc79-7130618bb455', modelId = 'fixture-model';
        try {
          const created = await owner.call('provider.create', {
            providerId, displayName: 'Fixture', enabled: true,
            connection: {driverKind: 'openai-compatible', auth: {type: 'anonymous'}, baseUrl: tui.model.url},
            models: [modelId, 'fixture-text'].map(id => ({
              modelId: id, displayName: id, status: 'active', capabilities: {
                modalities: id === modelId ? ['text', 'image'] : ['text'], vision: id === modelId,
                audio: false, toolCalling: true, streaming: true, structuredOutput: true, reasoning: false,
                contextWindow: 128000, maxOutputTokens: 4096,
              },
            })),
          });
          assert.ok(created.result, JSON.stringify(created.error));
          const selected = await owner.call('provider.select', {providerId,modelId});
          assert.ok(selected.result, JSON.stringify(selected.error));
        } finally {
          owner.stream.destroy();
        }
        const localPng = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC', targetPng = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC';
        const photo = path.join(tui.root, 'photo.png');
        fs.writeFileSync(photo, Buffer.from(localPng, 'base64'));
        fs.writeFileSync(path.join(project, 'photo.png'), Buffer.from(targetPng, 'base64'));
        const command = [tui.binary, '--home', tui.home, 'share', 'connect', address, '--'];
        execFileSync(command[0], [...command.slice(1), 'mcp', 'list'], {input: code + '\n', env, cwd: project, timeout: 20000, stdio: ['pipe','pipe','pipe']});
        for (const args of [[], ['--fullscreen']]) {
          const terminal = await tui.launch([...args, '--cwd', project], {command, env, cols: 110, rows: 32, waitForComposer: true});
          terminal.send('Compare ');
          terminal.paste(source);
          await terminal.waitFor('[notes.txt]');
          terminal.send(' to @notes');
          await terminal.waitFor('@notes.txt');
          terminal.key('Tab', 'Enter');
          await terminal.waitFor(ANSWER);
          const sent = lastTurnText(tui.model);
          assert.ok(sent.includes('[@notes.txt](' + path.join(project, name) + ')'), sent);
          const ref = /\[notes\.txt\]\(<?([^)>]+)>?\)/.exec(sent);
          assert.ok(ref, sent);
          assert.ok(ref[1].startsWith(fs.realpathSync(targetHome) + path.sep), ref[1]);
          assert.equal(fs.readFileSync(ref[1], 'utf8'), 'keyboard-side notes');
          const prompt = 'Compare pictures ' + (args.length ? 'fullscreen' : 'scrollback');
          terminal.send(prompt + ' ');
          terminal.paste(photo);
          await terminal.waitFor('[Image #1]');
          terminal.send(' and @photo');
          await terminal.waitFor('@photo.png');
          terminal.key('Tab', 'Enter');
          const pictures = await waitForRequest(tui.model, request => request.tools?.length && userText(request).includes(prompt) &&
            (lastMessage(request).content ?? []).some?.(part => part.type === 'image_url'));
          const urls = lastMessage(pictures.body).content.filter(part => part.type === 'image_url').map(part => part.image_url.url);
          assert.deepEqual(urls, [localPng,targetPng].map(bytes => 'data:image/png;base64,' + bytes));
          await terminal.waitFor(ANSWER);
          await exitWith(terminal);
        }
        const line = await tui.launch(['--no-tui', '--cwd', project], {command, env, cols: 120, rows: 30});
        await line.waitFor('Enter: send');
        line.send('Line comparison ');
        line.paste(source);
        line.send(' and @photo');
        await line.waitFor('* photo.png');
        line.key('Tab', 'Enter');
        const lineRequest = await waitForRequest(tui.model, request =>
          request.tools?.length && userText(request).includes('Line comparison'));
        const content = lastMessage(lineRequest.body).content;
        assert.equal(content.find(part => part.type === 'image_url')?.image_url.url, 'data:image/png;base64,' + targetPng);
        const uploaded = /\[notes\.txt\]\(<?([^)>]+)>?\)/.exec(content.filter(part => part.type === 'text').map(part => part.text).join(''));
        assert.ok(uploaded);
        assert.equal(fs.readFileSync(uploaded[1], 'utf8'), 'keyboard-side notes');
        await line.waitFor('Enter: send');
        line.send('/exit');
        line.key('Enter');
        assert.equal((await line.waitForExit()).status, 0);
        await tui.runCommandAsync([...command.slice(1), '--cwd', project, 'exec', '-p', 'Inspect headless photo', '--image', photo], {env});
        const headless = await waitForRequest(tui.model, request => request.tools?.length && userText(request).includes('Inspect headless photo'));
        assert.ok(userText(headless.body).includes(localPng));
        const plain = await tui.launch(['--no-tui', '--cwd', project, '--provider', providerId, '--model', 'fixture-text'], {command, env});
        await plain.waitFor('Enter: send');
        plain.send('Text model file ');
        plain.paste(photo);
        plain.send(' and @photo');
        await plain.waitFor('* photo.png');
        plain.key('Tab', 'Enter');
        const textOnly = await waitForRequest(tui.model, request => request.tools?.length && userText(request).includes('Text model file'));
        const text = userText(textOnly.body);
        assert.ok(text.includes(path.join(project, 'photo.png')), text);
        assert.ok(!text.includes('image_url'), text);
        const storedPhoto = /\[photo\.png\]\(<?([^)>]+)>?\)/.exec(text);
        assert.ok(storedPhoto, text);
        assert.equal(fs.readFileSync(storedPhoto[1]).toString('base64'), localPng);
        await plain.waitFor('Enter: send');
        plain.send('/exit');
        plain.key('Enter');
        assert.equal((await plain.waitForExit()).status, 0);
      } finally {
        server('daemon', 'stop');
      }
    },
  },
  {
    name: 'file_mention_inserts_a_workspace_link',
    area: 'composer',
    title: 'The @ picker lists the workspace and inserts the chosen file into the draft',
    async run(tui) {
      await tui.setup({
        files: {
          'lantern-notes.md': '# Notes\n\nThe fixture note mentions a lantern.\n',
          'src/app.ts': 'export const answer = 42;\n',
        },
        respond: () => ({text: ANSWER}),
      });
      const workspace = fs.realpathSync(path.join(tui.root, 'workspace'));
      const terminal = await tui.launch(['--cwd', workspace], {waitForComposer: true});

      terminal.send('read @lantern');
      await terminal.waitFor('Files');
      await terminal.waitFor('@lantern-notes.md');
      terminal.key('Enter');
      await terminal.waitFor('@lantern-notes.md', {describe: 'the inserted mention'});
      // Typing a path prefix completes to the file under it, so a directory is
      // picked the way a file is.
      terminal.send('@sr');
      await terminal.waitFor('@src/');
      terminal.key('Tab');
      await terminal.waitFor('@src/app.ts', {describe: 'the completed directory prefix'});
      terminal.key('Tab');
      terminal.key('Enter');
      await terminal.untilComposer();
      await terminal.waitFor(ANSWER);

      const sent = lastTurnText(tui.model);
      for (const name of ['lantern-notes.md', 'src/app.ts']) {
        const link = `[@${name}](${path.join(workspace, name)})`;
        assert(sent.includes(link), `the prompt links ${name}: ${sent}`);
      }

      await exitWith(terminal);
    },
  },
  {
    name: 'home_commands_without_a_session_answer_and_send_nothing',
    area: 'no-session',
    title: 'Commands that need a session stay hidden at home; /mcp list keeps the draft',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const backspace = (terminal, count) => {
        for (let index = 0; index < count; index += 1) terminal.key('BSpace');
      };
      for (const args of [[], ['--fullscreen']]) {
        const terminal = await tui.launch(args, {waitForComposer: true});
        await terminal.waitFor('Welcome to DIM');
        terminal.send('kept draft');
        await terminal.waitFor('kept draft');

        terminal.key('C-p');
        await terminal.waitFor(/Commands|Suggestions|Command Palette/, {describe: 'the command palette'});
        terminal.send('export');
        await terminal.waitFor('No matches');
        terminal.key('Enter');
        await terminal.waitFor('/export needs a session');
        await terminal.waitFor('kept draft');
        assert(terminal.capture().includes('kept draft'), 'the draft survives /export');

        terminal.key('C-p');
        await terminal.waitFor(/Commands|Suggestions|Command Palette/, {describe: 'the command palette'});
        terminal.send('queue');
        await terminal.waitFor('No matches');
        terminal.key('Enter');
        await terminal.waitFor('/queue needs a session');
        await terminal.waitFor('kept draft');
        assert(terminal.capture().includes('kept draft'), 'the draft survives /queue');

        terminal.key('C-p');
        await terminal.waitFor(/Commands|Suggestions|Command Palette/, {describe: 'the command palette'});
        terminal.send('compact');
        terminal.key('Enter');
        await terminal.waitFor('/compact needs a session');
        await terminal.waitFor('kept draft');
        assert(terminal.capture().includes('kept draft'), 'the draft survives /compact');

        terminal.key('C-p');
        await terminal.waitFor(/Commands|Suggestions|Command Palette/, {describe: 'the command palette'});
        terminal.send('mcp list');
        await terminal.waitFor('/mcp', {describe: 'the /mcp entry'});
        terminal.key('Enter');
        await terminal.waitFor('No MCP server is configured.');
        await terminal.waitFor('kept draft');
        assert(terminal.capture().includes('kept draft'), 'the draft survives /mcp list');

        assert(
          !terminal.capture({history: true}).includes('┃ kept draft'),
          'the commands never sent the draft',
        );
        assert.equal(tui.model.requests.length, 0, 'no home command asked the fixture model');

        for (let index = 0; index < 'kept draft'.length; index += 1) terminal.key('BSpace');
        await terminal.waitForAbsent('kept draft');
        await exitWith(terminal);
      }
    },
  },
  {
    name: 'hook_context_and_stop_follow_up_stay_status_rows',
    area: 'hooks',
    title: 'A prompt hook context and a stop follow-up draw one closed row each and reach the model',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const workspace = fs.realpathSync(path.join(tui.root, 'workspace'));
      const script = path.join(workspace, '.dimcode', 'stop-hook.sh');
      fs.mkdirSync(path.dirname(script), {recursive: true});
      fs.writeFileSync(
        script,
        [
          `if [ -f ${quote(path.join(workspace, '.dimcode', 'stop-once'))} ]; then exit 0; fi`,
          `: > ${quote(path.join(workspace, '.dimcode', 'stop-once'))}`,
          `printf '%s' '{"decision":"block","reason":"run the suite\\nfix parser::tests\\nkeep the diff small"}'`,
          '',
        ].join('\n'),
      );
      fs.writeFileSync(
        path.join(workspace, '.dimcode', 'hooks.json'),
        JSON.stringify({
          hooks: {
            UserPromptSubmit: [
              {hooks: [{type: 'command', command: "printf 'SEARCH-MEMORY-FIRST\\n'"}]},
            ],
            Stop: [{hooks: [{type: 'command', command: `sh ${quote(script)}`}]}],
          },
        }),
      );
      tui.runCommand(['--home', tui.home, '--model-config', tui.modelFile, 'hooks', 'enable'], {cwd: workspace});
      const operator = 'why does the parser stall?';
      const terminal = await tui.launch(['--cwd', workspace], {waitForComposer: true});

      await terminal.sendPrompt(operator);
      await terminal.waitFor(ANSWER);
      await terminal.waitFor('Hook context · 1 line ▸');
      assert(!terminal.capture().includes('SEARCH-MEMORY-FIRST'), 'a closed hook row keeps its body closed');

      const turn = await waitForRequest(
        tui.model,
        (request) => (request.tools ?? []).length > 0 && userText(request).includes(operator),
        {describe: 'the prompt-hook turn'},
      );
      assert(
        userText(turn.body).includes('SEARCH-MEMORY-FIRST'),
        'the hook context reaches the model with the operator words',
      );
      assert(
        userText(turn.body).indexOf(operator) < userText(turn.body).indexOf('SEARCH-MEMORY-FIRST'),
        'the operator words stay the message and the hook context follows',
      );

      await terminal.waitFor('Stop hook follow-up · 3 lines ▸', {timeout: 30_000});
      assert(
        !terminal.capture({history: true}).includes('1 lines'),
        'a one-line hook context is named in the singular',
      );
      assert(
        !terminal.capture({history: true}).includes('<dim-hooks'),
        'the marker is the model\'s, not the transcript\'s',
      );
      for (const line of ['run the suite', 'fix parser::tests', 'keep the diff small']) {
        assert(!terminal.capture().includes(line), `a closed follow-up keeps ${line} out of the transcript`);
      }
      await waitForRequest(
        tui.model,
        (request) =>
          (request.tools ?? []).length > 0 &&
          userText(request).includes('<dim-hooks kind="follow-up">'),
        {describe: 'the stop-hook follow-up turn'},
      );

      terminal.send('/tools');
      terminal.key('Enter');
      await terminal.waitFor('Hook context · 1 line ▸');
      terminal.send('/tools');
      terminal.key('Enter');
      await terminal.waitFor('Hook context · 1 line ▾');
      await terminal.waitFor('SEARCH-MEMORY-FIRST');
      await terminal.waitFor('Stop hook follow-up · 3 lines ▾');
      await terminal.waitFor('fix parser::tests');
      terminal.send('/tools');
      terminal.key('Enter');
      await terminal.waitFor('Hook context · 1 line ▸');
      assert(!terminal.capture().includes('SEARCH-MEMORY-FIRST'), 'the row closes again');

      await exitWith(terminal);
    },
  },
  {
    name: 'remote_resume_lists_sibling_worktree_sessions',
    area: 'commands',
    title: 'List sessions in sibling worktrees of the selected App Server',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const repo = fs.realpathSync(path.join(tui.root, 'workspace'));
      const sibling = path.join(tui.root, 'linked checkout');
      const single = path.join(tui.root, 'single checkout');
      const targetHome = path.join(tui.root, 'receiver');
      const target = ['--home', targetHome, '--model-config', tui.modelFile];
      const git = (...args) => execFileSync('git', ['-C', repo, ...args], {env: tui.environment({}), stdio: 'pipe'});
      git('init', '-q');
      fs.mkdirSync(path.join(repo, 'sub'));
      fs.writeFileSync(path.join(repo, 'sub', 'seed'), 'fixture');
      git('add', 'sub/seed');
      git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'initial');
      git('worktree', 'add', '--detach', sibling);
      git('clone', '-q', repo, single);
      const bin = path.join(tui.root, 'keyboard-bin');
      fs.mkdirSync(bin);
      const marker = path.join(bin, 'called');
      fs.writeFileSync(path.join(bin, 'git'), `#!/bin/sh\n: > ${quote(marker)}\nexit 1\n`, {mode: 0o700});
      try {
        for (const [cwd, title] of [[path.join(sibling, 'sub'), 'linked checkout session'], [path.join(single, 'sub'), 'single checkout session']]) {
          const output = await tui.runCommandAsync([...target, '--cwd', cwd, 'exec', '--json', '-p', title]);
          const id = output.trim().split('\n').map(line => JSON.parse(line).params?.sessionId).find(Boolean);
          assert(id, 'the target created a session');
          tui.runCommand([...target, 'session', 'rename', id, title]);
        }
        const env = {
          DIMCODE_TERMINAL_PROXY: path.join(targetHome, 'rust', 'daemon.sock'),
          DIMCODE_TERMINAL_NAME: 'Build host', DIMCODE_TERMINAL_ID: 'fixture', DIMCODE_TERMINAL_ADDRESS: '127.0.0.1:1',
          PATH: bin + path.delimiter + process.env.PATH,
        };
        for (const mode of [[], ['--fullscreen']]) {
          for (const [cwd, included, excluded] of [
            [path.join(repo, 'sub'), 'linked checkout session', 'single checkout session'],
            [path.join(single, 'sub') + '/', 'single checkout session', 'linked checkout session'],
          ]) {
            const terminal = await tui.launch(mode, {
              command: [tui.binary, '--home', tui.home], env: {...env, DIMCODE_TERMINAL_WORKSPACE: cwd}, cols: 112, rows: 30,
            });
            await terminal.untilComposer();
            terminal.send('/resume');
            terminal.key('Enter');
            await terminal.waitFor('Sessions · This repository');
            const screen = await terminal.waitFor(included);
            assert(!screen.includes(excluded));
            terminal.key('C-s');
            await terminal.waitFor(excluded);
            terminal.key('Escape');
            await terminal.waitForAbsent('Sessions · All workspaces');
            terminal.key('Escape');
            terminal.key('Escape');
            await terminal.untilComposer();
            await exitWith(terminal);
          }
        }
        assert(!fs.existsSync(marker), 'the terminal must never run Git against target paths');
      } finally {
        tui.runCommand([...target, 'daemon', 'stop']);
      }
    },
  },
  {
    name: 'fullscreen_resume_click_opens_the_pointed_session',
    area: 'commands',
    title: 'Fullscreen resume clicks open the pointed session, never confirm deletion or activate padding',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      for (const title of ['Mouse session Alpha', 'Mouse session Beta']) {
        const output = await tui.runCommandAsync([
          '--home', tui.home, '--model-config', tui.modelFile, 'exec', '--json', '-p', title,
        ]);
        const id = output.trim().split('\n').map((line) => JSON.parse(line).params?.sessionId).find(Boolean);
        assert(id, 'the fixture created a session');
        tui.runCommand(['--home', tui.home, '--model-config', tui.modelFile, 'session', 'rename', id, title]);
      }
      const terminal = await tui.launch(['--fullscreen'], {waitForComposer: true, cols: 100, rows: 24});
      terminal.send('/resume');
      terminal.key('Enter');
      await terminal.waitFor('Mouse session Alpha');
      await terminal.waitFor('Mouse session Beta');
      const cellOf = (text) => {
        const lines = terminal.capture({join: false}).split('\n');
        const row = lines.findIndex((line) => line.includes(text));
        assert(row >= 0, `missing ${text}\n${lines.join('\n')}`);
        return {col: lines[row].indexOf(text) + 1, row: row + 1};
      };
      const mouse = (button, {col, row}, release = false) =>
        terminal.bytes(Buffer.from(`\x1b[<${button};${col};${row}${release ? 'm' : 'M'}`));
      const click = (cell) => { mouse(0, cell); mouse(0, cell, true); };
      const alpha = cellOf('Mouse session Alpha');
      const beta = cellOf('Mouse session Beta');
      mouse(0, alpha);
      mouse(32, beta);
      mouse(0, alpha, true);
      mouse(0, alpha);
      mouse(0, beta, true);
      click({col: 1, row: alpha.row});
      const alphaLine = terminal.capture({join: false}).split('\n')[alpha.row - 1];
      const alphaBorder = alphaLine.indexOf('│', alpha.col - 1);
      assert(alphaLine[alphaBorder - 1] === ' ', 'the session row has interior padding');
      click({col: alphaBorder, row: alpha.row});
      click({col: alpha.col, row: cellOf('╭─ Sessions').row + 1});
      mouse(0, alpha);
      mouse(65, alpha);
      mouse(0, alpha, true);
      await sleep(150);
      assert(terminal.capture().includes('Enter open'), 'invalid gestures and wheel leave the list open');
      terminal.key('C-x');
      await terminal.waitFor('Enter confirm');
      click(alpha);
      await sleep(150);
      assert(terminal.capture().includes('Enter confirm'), 'clicking a session cannot confirm deletion');
      terminal.key('Escape');
      await terminal.waitFor('Enter open');
      terminal.send('Alpha');
      await terminal.waitFor('> Alpha');
      await terminal.waitFor('Mouse session Alpha');
      click(cellOf('Mouse session Alpha'));
      await terminal.waitForAbsent('Enter open');
      await terminal.waitFor('Mouse session Alpha');
      assert(!terminal.capture().includes('Mouse session Beta'), 'the clicked filtered session, not the old selection, opens');
      await closeCommandPalette(terminal);
      terminal.key('C-u');
      terminal.send('/timeline');
      terminal.key('Enter');
      await terminal.waitFor('Enter actions');
      click(cellOf('#1'));
      await terminal.waitFor('╭─ Timeline actions');
      click(cellOf('5. Fork session'));
      await sleep(150);
      assert(terminal.capture().includes('╭─ Timeline actions'), 'Timeline action choices remain keyboard-only');
      terminal.key('Escape');
      await terminal.waitFor('Enter actions');
      terminal.key('Escape');
      await terminal.waitForAbsent('Enter actions');
      await closeCommandPalette(terminal);
      terminal.key('C-u');
      terminal.send('/lines');
      terminal.key('Enter');
      await terminal.waitFor('Enter show');
      click(cellOf('the session itself'));
      await terminal.waitForAbsent('Enter show');
      await exitWith(terminal);
    },
  },
  {
    name: 'devices_open_remote_directory_and_return_to_local',
    area: 'commands',
    title: 'Switch targets from Home, pair once, browse the target and return in both layouts',
    async run(tui) {
      let complete, waitingFor;
      const includesInput = (request, text) => request.tools?.length && request.messages.some(message =>
        message.role === 'user' && typeof message.content === 'string' && message.content.includes(text));
      await tui.setup({respond: async request => {
        if (waitingFor && includesInput(request, waitingFor)) {
          waitingFor = undefined;
          await new Promise(resolve => { complete = resolve; });
          return {text: 'Remote work finished'};
        }
        if (request.tools?.length && userText(request).includes('request fixture approval') && lastMessage(request).role !== 'tool') {
          return {toolCalls: [{name: 'exec', arguments: {command: 'echo decision-fixture'}}]};
        }
        if (userText(request).includes('Draft for the side task')) return {text: 'Side draft delivered'};
        return {text: ANSWER};
      }});
      const env = tui.environment({DIMCODE_SHARING_LISTEN: '127.0.0.1:0'});
      const tailnet = process.env.DIM_TEST_TAILNET_TMUX === '1';
      if (tailnet) Object.assign(env, {
        TS_CONTROL_URL: process.env.TS_CONTROL_URL, TS_AUTHKEY: 'test-only', TS_NO_LOGS_NO_SUPPORT: 'true',
      });
      if (!fs.existsSync(path.join(path.dirname(tui.binary), 'dim-sharing'))) {
        const terminal = await tui.launch([], {env, waitForComposer: true});
        terminal.send('/devices');
        terminal.key('Enter');
        await terminal.waitFor('This computer');
        terminal.key('Home', 'Enter');
        await terminal.waitFor('This computer · Sessions');
        await terminal.waitFor('New session…');
        return;
      }
      const remoteHome = path.join(tui.root, 'other');
      const project = path.join(tui.root, 'remote-project');
      fs.mkdirSync(project);
      fs.mkdirSync(path.join(project, 'vendor'));
      fs.mkdirSync(path.join(project, '.fixture-hidden'));
      const remote = (...args) => execFileSync(tui.binary, ['--home', remoteHome, '--model-config', tui.modelFile, ...args],
        {encoding: 'utf8', env, cwd: project, timeout: 20000});
      if (tailnet) {
        remote('share', 'tailscale', 'backend', 'office');
        remote('share', 'tailscale', 'allow', 'keyboard-dial-1');
        execFileSync(tui.binary, ['--home', tui.home, 'share', 'tailscale', 'backend', 'keyboard'], {env});
        const keyboard = execFileSync(path.join(path.dirname(tui.binary), 'dim-sharing'),
          ['--home', path.join(tui.home, 'rust'), 'known', '--picker'], {env, encoding: 'utf8'});
        assert.equal(JSON.parse(keyboard).methods.includes('tailscale'), true, 'the keyboard node must be signed in before opening the picker');
      }
      const shared = JSON.parse(remote('share', 'enable'));
      try {
        remote('share', 'rename', 'OfficeFixture');
        for (const [index, args] of [[], ['--fullscreen']].entries()) {
          const terminal = await tui.launch([...args, '--cwd', project], {env, waitForComposer: true, cols: 120, rows: 36});
          terminal.send('/devices');
          terminal.key('Enter');
          await terminal.waitFor('This computer');
          terminal.key('Escape');
          await terminal.waitForAbsent('Computers');
          terminal.key('Escape');
          terminal.key('Escape');
          await terminal.untilComposer();
          terminal.send('/devices');
          terminal.key('Enter');
          await terminal.waitFor('Add by address');
          terminal.key('End', 'Enter');
          await terminal.waitFor('Connection method');
          terminal.key('Home', 'Enter');
          await terminal.waitFor('Computer address');
          terminal.send('127.0.0.1');
          terminal.key('Enter');
          if (!index) {
            await terminal.waitFor('Pairing code');
            const {code} = JSON.parse(remote('share', 'pair-code'));
            terminal.send(code);
            assert(!terminal.capture().includes(code));
            terminal.key('Enter');
          }
          await terminal.waitFor('OfficeFixture · Sessions');
          terminal.key('End', 'Enter');
          await terminal.waitFor('Enter a path…');
          terminal.key('End', 'Enter');
          await terminal.waitFor('Directory path');
          terminal.send(project);
          terminal.key('Enter');
          await terminal.waitFor('vendor');
          assert(!terminal.capture().includes('.fixture-hidden'));
          assert(!terminal.capture().includes('Start a session here'));
          await terminal.waitFor('Ctrl+S start here');
          terminal.key('C-s');
          await terminal.waitFor('OfficeFixture:');
          terminal.send('/devices');
          terminal.key('Enter');
          await terminal.waitFor('This computer');
          terminal.key('Home', 'Enter');
          await terminal.waitForAbsent('OfficeFixture:');
          await closeCommandPalette(terminal);
          await terminal.waitFor('Ask anything');
          const owner = await tui.launch(['--cwd', project], {
            command: [tui.binary, '--home', remoteHome, '--model-config', tui.modelFile],
            env, waitForComposer: true,
          });
          const topic = `Work on remote fixture ${index}`;
          await owner.sendPrompt(topic);
          await owner.waitFor(ANSWER);
          const devicesOverDraft = async () => {
            terminal.key('C-p');
            await terminal.waitFor(/Commands|Suggestions|Command Palette/);
            terminal.send('devices');
            terminal.key('Enter');
            await terminal.waitFor('Remembered');
          };
          terminal.send('local draft ');
          terminal.paste(['one', 'two', 'three', 'four', 'five'].join('\n'));
          await terminal.waitFor('[... 5 lines]');
          await devicesOverDraft();
          terminal.key('Home', 'Down', 'Enter');
          await terminal.waitFor('OfficeFixture · Sessions');
          await terminal.waitFor('Live now (1)');
          terminal.key('Home', 'Enter');
          await terminal.waitFor('OfficeFixture · Live now (1)');
          terminal.key('Home', 'Enter');
          await terminal.waitFor('OfficeFixture:');
          await terminal.waitFor(topic);
          assert(!terminal.capture().includes('local draft'));
          terminal.send('remote draft');
          await devicesOverDraft();
          terminal.key('End', 'Enter');
          await terminal.waitFor('Connection method');
          terminal.key('Home', 'Enter');
          await terminal.waitFor('Computer address');
          terminal.send('127.0.0.1:1');
          terminal.key('Enter');
          await terminal.waitFor(/refused/i);
          terminal.key('Escape');
          await terminal.waitFor('This computer');
          terminal.key('Escape');
          await terminal.waitForAbsent('Computers');
          terminal.key('Escape');
          terminal.key('Escape');
          await terminal.waitFor('remote draft');
          const calls = turnRequests(tui.model).length;
          await devicesOverDraft();
          remote('share', 'reset');
          await terminal.waitFor('Reconnect OfficeFixture');
          terminal.key('Home', 'Enter');
          await terminal.waitFor('Pairing code');
          terminal.send(JSON.parse(remote('share', 'pair-code')).code);
          terminal.key('Enter');
          await terminal.waitForAbsent('Computers');
          await terminal.waitFor(topic);
          await terminal.waitFor('remote draft');
          assert.equal(turnRequests(tui.model).length, calls, 'reconnecting preserves unsent input');
          const working = `keep working after switch ${index}`;
          waitingFor = working;
          await owner.sendPrompt(working);
          await waitForRequest(tui.model, request => includesInput(request, working));
          await terminal.waitFor(working);
          await devicesOverDraft();
          terminal.key('Home', 'Enter');
          await terminal.waitForAbsent('OfficeFixture:');
          await terminal.waitFor('local draft');
          complete();
          await owner.waitFor('Remote work finished');
          complete = undefined;
          terminal.key('Enter');
          const local = await waitForRequest(tui.model, request => request.tools?.length
            && userText(request).includes('local draft') && userText(request).includes('[Pasted text:'));
          assert(!userText(local.body).includes('[... 5 lines]'), 'the draft retained its paste content');
          await terminal.waitFor(ANSWER);
          await checkDeviceDraftDestination(terminal, devicesOverDraft);
          if (terminal.capture().includes('Esc close')) {
            terminal.key('Escape');
            await sleep(100);
          }
          await closeCommandPalette(terminal);
          await terminal.waitFor('Ask anything');
          await exitWith(terminal);
          await exitWith(owner);
        }
        const switcher = await tui.launch(['--target', 'OfficeFixture', '--cwd', project], {env, waitForComposer: true});
        await switcher.sendPrompt('History before switching routes');
        await switcher.waitFor(ANSWER);
        switcher.send('Draft across routes');
        switcher.key('C-p');
        await switcher.waitFor(/Commands|Suggestions|Command Palette/);
        switcher.send('devices');
        switcher.key('Enter');
        await switcher.waitFor('Remembered');
        switcher.key('End', 'Enter');
        await switcher.waitFor('Connection method');
        switcher.key(tailnet ? 'End' : 'Home', 'Enter');
        await switcher.waitFor(tailnet ? 'MagicDNS' : 'Computer address');
        const alternative = tailnet ? 'office' : shared.addresses[0].replace('127.0.0.1', 'localhost');
        switcher.send(alternative);
        switcher.key('Enter');
        await switcher.waitForAbsent('Connection method');
        await switcher.waitFor('Draft across routes');
        await switcher.waitFor('History before switching routes');
        const records = JSON.parse(fs.readFileSync(path.join(tui.home, 'rust', 'sharing', 'devices.json')));
        assert.equal(Object.values(records.devices).length, 1);
        assert.deepEqual(Object.values(records.devices)[0].routes[0], {
          type: tailnet ? 'tailscale' : 'lan', endpoint: alternative,
        });
        if (tailnet) {
          switcher.key('C-p');
          await switcher.waitFor(/Commands|Suggestions|Command Palette/);
          switcher.send('devices');
          switcher.key('Enter');
          await switcher.waitFor('Remembered');
          remote('share', 'tailscale', 'allow', 'unlisted-client');
          await switcher.waitFor('Reconnect OfficeFixture');
          switcher.key('Home', 'Down', 'Down', 'Enter');
          await switcher.waitFor('OfficeFixture · Addresses');
          switcher.key('Home', 'Enter');
          await switcher.waitForAbsent('OfficeFixture · Addresses', {timeout: 35000});
          await switcher.waitFor('History before switching routes');
          await switcher.waitFor('Draft across routes');
          const reconnected = JSON.parse(fs.readFileSync(path.join(tui.home, 'rust', 'sharing', 'devices.json')));
          assert.equal(Object.values(reconnected.devices)[0].preferred, 'lan');
        }
        switcher.key('C-c');
        await switcher.waitForAbsent('Draft across routes');
        await exitWith(switcher);
        const named = await tui.launch(['--target', 'OfficeFixture'], {env});
        await named.waitFor('OfficeFixture · Sessions');
        named.key('Escape');
        await named.waitFor('Computers');
        named.key('Escape');
        await named.waitForAbsent('Computers');
        named.send('/devices');
        await named.waitFor('closes at /');
        named.key('Enter');
        await named.waitFor('This computer');
        named.key('C-c');
        await named.waitFor('Press Ctrl+C again to exit');
        named.key('C-c');
        assert.equal((await named.waitForExit()).status, 130);
        const alternate = shared.addresses[0].replace('127.0.0.1', 'localhost');
        execFileSync(tui.binary, ['--home', tui.home, 'share', 'connect', alternate, '--', 'mcp', 'list'],
          {env, timeout: 20000, stdio: ['ignore', 'pipe', 'pipe']});
        const store = path.join(tui.home, 'rust', 'sharing', 'devices.json');
        const saved = JSON.parse(fs.readFileSync(store));
        const routes = Object.values(saved.devices)[0].routes;
        const longAddress = '[fe80:1234:1234:1234:1234:1234:1234:1234%en0]:';
        routes.push(...[7411, 7412].map(port => ({type: 'lan', endpoint: longAddress + port})));
        for (const layout of [['--scrollback'], ['--fullscreen']]) {
          fs.writeFileSync(store, JSON.stringify(saved));
          const picker = await tui.launch(layout, {env, waitForComposer: true});
          picker.send('/devices');
          picker.key('Enter');
          await picker.waitFor('Remembered');
          picker.key('Home', 'Down', 'Enter');
          await picker.waitFor('OfficeFixture · Addresses');
          await picker.waitFor('127.0.0.1');
          assert(!picker.capture().includes(shared.addresses[0]));
          assert(!picker.capture().includes(alternate));
          picker.resize(40, 28);
          picker.key('End');
          await picker.waitFor('%en0');
          assert(!picker.capture().includes(':7412'));
          picker.key('Up');
          await picker.waitFor('%en0');
          assert(!picker.capture().includes(':7411'));
          picker.resize(110, 28);
          picker.key('Home', 'Down', 'Enter');
          await picker.waitFor('OfficeFixture · Sessions');
          const remembered = JSON.parse(fs.readFileSync(store));
          assert.equal(Object.values(remembered.devices)[0].routes[0].endpoint, shared.addresses[0]);
          picker.key('C-c');
          await picker.waitFor('Press Ctrl+C again to exit');
          picker.key('C-c');
          assert.equal((await picker.waitForExit()).status, 130);
        }
        const disconnected = await tui.launch(['--target', 'OfficeFixture'], {env});
        await disconnected.waitFor('OfficeFixture · Sessions');
        disconnected.key('End', 'Enter');
        await disconnected.waitFor('Enter a path…');
        await disconnected.waitFor('Ctrl+S start here');
        assert(!disconnected.capture().includes('Start a session here'));
        disconnected.key('C-s');
        remote('share', 'disable');
        await disconnected.waitFor('Disconnected · draft kept');
        disconnected.key('C-d');
        assert.equal((await disconnected.waitForExit()).status, 0);
        const secondHome = path.join(tui.root, 'second-sharing-computer');
        const second = (...args) => execFileSync(tui.binary,
          ['--home', secondHome, '--model-config', tui.modelFile, ...args], {env, encoding: 'utf8'});
        try {
          second('share', 'rename', 'OfficeFixture');
          const {addresses: [address]} = JSON.parse(second('share', 'enable'));
          const {code} = JSON.parse(second('share', 'pair-code'));
          execFileSync(tui.binary, ['--home', tui.home, 'share', 'connect', address, '--pair', '--', 'mcp', 'list'],
            {env, input: code + '\n', timeout: 20000});
        } finally {
          second('daemon', 'stop');
        }
        const beforeForget = JSON.parse(fs.readFileSync(store)).devices;
        const known = JSON.parse(execFileSync(path.join(path.dirname(tui.binary), 'dim-sharing'),
          ['--home', path.join(tui.home, 'rust'), 'known'], {env, encoding: 'utf8'}));
        const chosen = known.find(d => d.label === 'OfficeFixture-2');
        assert.equal(known.length, 2);
        const forget = await tui.launch([], {env, waitForComposer: true});
        forget.send('/devices');
        forget.key('Enter');
        await forget.waitFor('OfficeFixture-1');
        await forget.waitFor('OfficeFixture-2');
        forget.key('Home', 'Down', 'Down', 'C-x');
        await forget.waitFor('Forget the saved pairing for OfficeFixture-2?');
        forget.key('Escape');
        await forget.waitFor(/OfficeFixture-2[^\n]*Remembered/);
        assert.deepEqual(JSON.parse(fs.readFileSync(store)).devices, beforeForget);
        forget.key('Home', 'Down', 'Down', 'C-x');
        await forget.waitFor('Forget the saved pairing for OfficeFixture-2?');
        forget.key('y');
        await forget.waitFor('Remembered');
        delete beforeForget[chosen.identity];
        assert.deepEqual(JSON.parse(fs.readFileSync(store)).devices, beforeForget);
        forget.key('C-c');
        await forget.waitFor('Press Ctrl+C again to exit');
        forget.key('C-c');
        assert.equal((await forget.waitForExit()).status, 130);
      } finally {
        complete?.();
        remote('daemon', 'stop');
      }
    },
  },
  {
    name: 'devices_list_active_and_recent_by_activity',
    requiresSharing: true,
    area: 'commands',
    title: 'One activity-ordered Session list marks open Sessions with a dot and opens a recent one',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const env = tui.environment({DIMCODE_SHARING_LISTEN: '127.0.0.1:0'});
      const targetHome = path.join(tui.root, 'target');
      const olderDir = path.join(tui.root, 'older-project');
      const newerDir = path.join(tui.root, 'newer-project');
      fs.mkdirSync(olderDir, {recursive: true});
      fs.mkdirSync(newerDir, {recursive: true});
      const olderProject = fs.realpathSync(olderDir);
      const newerProject = fs.realpathSync(newerDir);
      const target = (...args) => execFileSync(
        tui.binary,
        ['--home', targetHome, '--model-config', tui.modelFile, ...args],
        {encoding: 'utf8', env, cwd: olderProject, timeout: 20000},
      );
      const shared = JSON.parse(target('share', 'enable'));
      const state = async () => {
        const client = await rpc(path.join(targetHome, 'rust', 'daemon.sock'));
        try {
          const active = (await client.call('session.active', {})).result;
          const page = (await client.call('session.catalog', {limit: 20, withPreview: true})).result;
          return {active, sessions: page.sessions};
        } finally {
          client.stream.destroy();
        }
      };
      const rename = async (sessionId, title) => {
        const client = await rpc(path.join(targetHome, 'rust', 'daemon.sock'));
        try {
          const reply = await client.call('session.rename', {sessionId, title});
          assert.ok(reply.result, JSON.stringify(reply.error));
        } finally {
          client.stream.destroy();
        }
      };
      const startOwner = async (project, prompt, title) => {
        const owner = await tui.launch(['--cwd', project], {
          command: [tui.binary, '--home', targetHome, '--model-config', tui.modelFile],
          env,
          waitForComposer: true,
        });
        await owner.sendPrompt(prompt);
        await owner.waitFor(ANSWER);
        const running = await state();
        const row = running.active.find(session => session.cwd === project);
        assert.ok(row, `the owner Session is active: ${JSON.stringify(running.active)}`);
        await rename(row.sessionId, title);
        await exitWith(owner);
        return row.sessionId;
      };
      try {
        target('share', 'rename', 'OfficeFixture');
        const terminal = await tui.launch([], {env, waitForComposer: true});
        terminal.send('/devices');
        terminal.key('Enter');
        await terminal.waitFor('Add by address');
        terminal.key('End', 'Enter');
        await terminal.waitFor('Connection method');
        terminal.key('Home', 'Enter');
        await terminal.waitFor('Computer address');
        terminal.send(shared.addresses[0]);
        terminal.key('Enter');
        await terminal.waitFor('Pairing code');
        terminal.send(JSON.parse(target('share', 'pair-code')).code);
        terminal.key('Enter');
        await terminal.waitFor('OfficeFixture · Sessions');
        await terminal.waitFor('No saved sessions yet.');
        terminal.key('Escape');
        await terminal.waitFor('Computers');
        terminal.key('Escape');
        await terminal.waitForAbsent('Computers');
        await closeCommandPalette(terminal);
        await terminal.waitFor('Ask anything');

        const olderId = await startOwner(olderProject, 'older fixture session', 'Older fixture');
        await sleep(80);
        const newerId = await startOwner(newerProject, 'newer fixture session', 'Newer fixture');
        await sleep(120);
        const idle = await state();
        assert.deepEqual(idle.active, [], 'closing the owners leaves no active Session');
        const older = idle.sessions.find(session => session.sessionId === olderId);
        const newer = idle.sessions.find(session => session.sessionId === newerId);
        assert.ok(older && newer);
        assert.ok(newer.updatedAt > older.updatedAt, 'the second Session is newer');

        terminal.send('/devices');
        terminal.key('Enter');
        await terminal.waitFor('Computers');
        await terminal.waitFor('OfficeFixture');
        terminal.key('Home', 'Down', 'Enter');
        await terminal.waitFor('OfficeFixture · Sessions');
        const recent = await terminal.waitFor('Older fixture');
        assert.ok(recent.includes('Live now (0)'));
        assert.ok(recent.includes('PROJECTS'));
        assert.ok(recent.includes('RECENT SESSIONS'));
        assert.ok(recent.indexOf('Newer fixture') < recent.indexOf('Older fixture'));
        assert.ok(!recent.includes('●'), 'a list with no open Session has no dot');
        terminal.key('End', 'Up', 'Enter');
        await terminal.waitFor('older fixture session', {history: true});
        await terminal.waitFor('OfficeFixture:');
        const opened = await state();
        const open = opened.active.find(session => session.sessionId === olderId);
        assert.ok(open, 'opening the recent row attaches the Session');
        assert.equal(typeof open.updatedAt, 'number');

        const observer = await tui.launch([], {env, waitForComposer: true});
        observer.send('/devices');
        observer.key('Enter');
        await observer.waitFor('Computers');
        await observer.waitFor('OfficeFixture');
        observer.key('Home', 'Down', 'Enter');
        await observer.waitFor('OfficeFixture · Sessions');
        const observed = await observer.waitFor('Older fixture');
        const lines = observed.split('\n');
        const olderRow = lines.find(line => line.includes('Older fixture'));
        const newerRow = lines.find(line => line.includes('Newer fixture'));
        assert.ok(olderRow.includes('●'), 'the open Session carries the dot');
        assert.ok(!newerRow.includes('●'), 'a recent Session has no dot');
        assert.ok(observed.indexOf('Newer fixture') < observed.indexOf('Older fixture'));
        assert.ok(!observed.includes('Running') && !observed.includes('Attached'));
        assert.ok(observed.indexOf('Older fixture') < observed.indexOf('New session…'));
        observer.key('Escape');
        await observer.waitFor('Computers');
        await observer.waitFor('OfficeFixture');
        observer.key('Escape');
        await observer.waitForAbsent('Computers');
        await closeCommandPalette(observer);
        await observer.waitFor('Ask anything');
        await exitWith(observer);
        await exitWith(terminal);
      } finally {
        try {
          target('daemon', 'stop');
        } catch {
        }
      }
    },
  },
  {
    name: 'settings_refresh_open_tailnet_addresses',
    area: 'commands',
    title: 'Open Tailscale address and pairing-code pages follow listener readiness',
    requiresSharing: true,
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch(['--fullscreen'], {waitForComposer: true, cols: 90, rows: 36});
      const share = (...args) => JSON.parse(tui.runCommand(['--home', tui.home, 'share', ...args]));
      share('tailscale', 'backend', 'settings-test');
      share('method', 'tailscale', 'on');
      const file = path.join(tui.home, 'rust', 'sharing', 'listener.json');
      const deadline = Date.now() + 15000;
      while (share('status').types[0]?.state !== 'needs-config') {
        assert.ok(Date.now() < deadline, 'the isolated listener settled');
        await sleep(100);
      }
      const snapshot = JSON.parse(fs.readFileSync(file, 'utf8'));
      const address = '100.64.0.42';
      const publish = ready => {
        const link = {...snapshot.types[0], state: ready ? 'ready' : 'unavailable',
          routes: ready ? [{address}] : [], error: ready ? undefined : 'node-key-expired'};
        fs.writeFileSync(file + '.next', JSON.stringify({...snapshot, types: [link]}), {mode: 0o600});
        fs.renameSync(file + '.next', file);
      };
      publish(true);
      terminal.send('/settings');
      terminal.key('Enter');
      await terminal.waitFor('Language');
      terminal.key('End', 'Enter');
      await terminal.waitFor(/Tailscale\s+on/);
      terminal.key('Home', 'Down', 'Enter');
      await terminal.waitFor('Allowed node or tag');
      terminal.key('End', 'Enter');
      await terminal.waitFor(address);
      publish(false);
      await terminal.waitForAbsent(address);
      await terminal.waitFor('Esc back');
      publish(true);
      await terminal.waitFor(address);
      terminal.key('Escape', 'Escape');
      await terminal.waitFor('Dim account remote access');
      terminal.key('End', 'Up', 'Enter');
      await terminal.waitFor('Valid for five minutes');
      await terminal.waitFor(address);
      const code = /\b[0-9A-HJKMNP-TV-Z]{4}(?:-[0-9A-HJKMNP-TV-Z]{4}){2,3}\b/.exec(terminal.capture())?.[0];
      assert.ok(code, 'the pairing page displays a complete code');
      publish(false);
      await terminal.waitForAbsent(address);
      assert.ok(terminal.capture().includes(code), 'expiry preserves the displayed invitation');
      publish(true);
      await terminal.waitFor(address);
      assert.ok(terminal.capture().includes(code), 'renewal preserves the same invitation');
    },
  },
  {
    name: 'settings_manage_inbound_sharing',
    area: 'commands',
    title: 'Settings controls inbound access, issues a readable one-time code and revokes pairings',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch(['--fullscreen'], {
        env: {DIMCODE_SHARING_LISTEN: '127.0.0.1:0'}, waitForComposer: true, cols: 90, rows: 36,
      });
      terminal.send('/settings');
      terminal.key('Enter');
      await terminal.waitFor('Language');
      terminal.key('End');
      if (!fs.existsSync(path.join(path.dirname(tui.binary), 'dim-sharing'))) {
        assert(!terminal.capture().includes('Remote access'));
        return;
      }
      const status = () => JSON.parse(execFileSync(tui.binary, ['--home', tui.home, 'share', 'status'], {
        env: tui.environment({}), encoding: 'utf8',
      }));
      assert.equal(status().enabled, false);
      await terminal.waitFor('Remote access');
      terminal.key('Enter');
      await terminal.waitFor('Dim account remote access');
      await terminal.waitFor(/LAN\s+off/);
      terminal.key('Space');
      await terminal.waitFor(/LAN\s+on/);
      assert.equal(status().tailnetEnabled, false);
      assert.ok(!('code' in status()) && !('token' in status()));
      terminal.key('Enter', 'Down', 'Enter');
      await terminal.waitFor('Enter save');
      terminal.send('-fixture');
      terminal.key('Enter');
      await terminal.waitFor('-fixture');
      await terminal.waitFor('Revoke all local pairings');
      terminal.key('Escape', 'End', 'Up', 'Enter');
      await terminal.waitFor('Valid for five minutes');
      const pattern = /\b[0-9A-HJKMNP-TV-Z]{4}(?:-[0-9A-HJKMNP-TV-Z]{4}){3}\b/;
      const code = pattern.exec(terminal.capture())?.[0];
      assert.ok(code, 'a person can read the complete code from the settings page');
      const clientHome = path.join(tui.home, 'pairing-client');
      const address = /\b127\.0\.0\.1\b(?!:)/.exec(terminal.capture())?.[0];
      assert.ok(address, 'the invitation shows an IP without a port');
      assert.notEqual(status().addresses[0], address + ':7443');
      const connectArgs = ['--home', clientHome, 'share', 'connect', address, '--', 'mcp', 'list'];
      execFileSync(tui.binary, connectArgs, {env: tui.environment({}), input: code.toLowerCase() + '\n', timeout: 20000, stdio: 'pipe'});
      execFileSync(tui.binary, connectArgs, {env: tui.environment({}), input: '', timeout: 20000, stdio: 'pipe'});
      terminal.key('Escape');
      await terminal.waitFor('Dim account remote access');
      terminal.key('Home', 'Enter', 'End', 'Enter');
      await terminal.waitFor('Disconnect LAN and Tailscale');
      terminal.key('y');
      await terminal.waitFor('Allow connections');
      terminal.key('Escape');
      await terminal.waitFor('Dim account remote access');
      terminal.key('Space');
      await terminal.waitFor(/LAN\s+off/);
      assert.equal(status().enabled, false);
      terminal.key('Enter', 'End', 'Enter');
      await terminal.waitFor('Disconnect LAN and Tailscale');
      terminal.key('y');
      await terminal.waitFor('Allow connections');
      assert.equal(status().enabled, false);
      terminal.key('Escape');
      await terminal.waitFor('Dim account remote access');
      terminal.key('Space');
      await terminal.waitFor(/LAN\s+on/);
      terminal.key('End', 'Up', 'Enter');
      await terminal.waitFor('five minutes');
      const replacement = pattern.exec(terminal.capture())?.[0];
      assert.ok(replacement && replacement !== code);
    },
  },
  {
    name: 'slash_palette_lists_curated_commands_and_settings',
    area: 'commands',
    title: 'The command palette keeps its curated order and opens a settings panel',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch([], {waitForComposer: true});

      terminal.send('/');
      await terminal.waitFor(/Commands|Suggestions/);
      await terminal.waitFor('/new');
      const palette = terminal.capture();
      assert(palette.includes('type filter'), 'the palette names its keyboard actions');
      assert(palette.indexOf('/new') < palette.indexOf('/resume'), 'the curated order puts /new first');
      assert(palette.indexOf('/resume') < palette.indexOf('/models'), 'the curated order follows /new');

      terminal.send('settings');
      await terminal.waitFor('/settings');
      terminal.key('Enter');
      await terminal.waitFor('Settings');
      await terminal.waitFor('Theme');
      await terminal.waitFor('Language');
      terminal.key('Escape');
      await terminal.waitFor('/settings', {describe: 'the command list returns'});
      terminal.key('Escape');
      terminal.key('Escape');
      await terminal.waitForAbsent('/settings');

      terminal.send('/keys');
      terminal.key('Enter');
      await terminal.waitFor('Enter submit when idle', {history: true});
      await terminal.waitForAbsent('Commands');

      await exitWith(terminal);
    },
  },
  {
    name: 'command_panel_round_trip_restores_draft_and_paste',
    area: 'commands',
    title: 'A panel opened from / returns the draft, its paste token and the command list',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      for (const args of [[], ['--fullscreen']]) {
        const terminal = await tui.launch(args, {waitForComposer: true});
        terminal.send('remote draft');
        terminal.paste('one\ntwo\nthree\nfour');
        await terminal.waitFor('[... 4 lines]');

        terminal.key('C-p');
        await terminal.waitFor(/Commands|Suggestions|Command Palette/, {describe: 'the command palette'});
        terminal.send('settings');
        terminal.key('Enter');
        await terminal.waitFor('Default send mode');

        terminal.key('Escape');
        await terminal.waitFor('/settings', {describe: 'the command list returns at the panel root'});
        terminal.key('Escape');
        await terminal.waitFor('/', {describe: 'the filter is cleared'});
        terminal.key('Escape');
        await terminal.waitFor('remote draft', {describe: 'the replaced draft returns'});
        await terminal.waitFor('[... 4 lines]', {describe: 'the paste token returns with the draft'});

        terminal.key('C-c');
        await terminal.waitForAbsent('remote draft');
        await exitWith(terminal);
      }
    },
  },
  ...['scrollback', 'fullscreen'].map((mode) => ({
    name: `${mode}_slash_at_draft_start_stays_literal`,
    area: 'commands',
    title: 'A slash typed at Home in a non-empty draft never executes as a command',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const args = ['--cwd', path.join(tui.root, 'workspace')];
      if (mode === 'fullscreen') args.push('--fullscreen');
      const terminal = await tui.launch(args, {waitForComposer: true});
      for (const suffix of ['', ' ']) {
        const after = tui.model.requests.length;
        terminal.send(`keys${suffix}`);
        terminal.key('Home');
        terminal.send('/');
        const draft = /^\s*│ (?:› )?\/keys\s*│/m;
        const screen = await terminal.waitFor(draft);
        assert(!/type filter|Command Palette/.test(screen), 'the draft did not open a command palette');
        for (let i = 0; i < 2; i += 1) {
          terminal.key('Escape');
          await sleep(100);
          assert.match(terminal.capture(), draft);
        }
        terminal.key('Enter');
        await waitForRequest(tui.model, (request) => request.tools?.length && userText(request).trim() === '/keys', {after});
        await terminal.waitFor(ANSWER);
        await terminal.untilComposer();
      }
      assert(!terminal.capture({history: true}).includes('Enter submit when idle'), 'a literal /keys did not run');
      terminal.send('/keys');
      terminal.key('Enter');
      await terminal.waitFor('Enter submit when idle', {history: true});
    },
  })),
  {
    name: 'palette_tab_completes_and_enter_runs_the_command',
    area: 'commands',
    title: 'Tab in the palette completes the command, never runs it, and Enter still runs it',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      for (const args of [[], ['--fullscreen']]) {
        const terminal = await tui.launch(args, {waitForComposer: true});

        terminal.send('/ke');
        terminal.key('Tab');
        await terminal.waitFor('/keys');
        terminal.send('x');
        await terminal.waitFor('keysx');
        assert(!terminal.capture({history: true}).includes('Enter submit when idle'), 'Tab completed without running it');
        terminal.key('C-c');
        await terminal.waitForAbsent('keysx');

        // Repeated Tab keeps completing the palette's selection and never
        // exits it, so the draft still takes the next typed character.
        terminal.send('/');
        for (let index = 0; index < 3; index += 1) terminal.key('Tab');
        terminal.send('x');
        await terminal.waitFor('newx', {describe: 'the repeated completion'});
        terminal.key('C-c');
        await terminal.waitForAbsent('newx');

        terminal.send('/ke');
        terminal.key('Tab');
        await terminal.waitFor('/keys');
        terminal.key('Enter');
        await terminal.waitFor('Enter submit when idle', {history: true});

        assert.equal(tui.model.requests.length, 0, 'completing a command reaches no model');
        await exitWith(terminal);
      }
    },
  },
  {
    name: 'branch_title_entry_and_lines_display',
    area: 'commands',
    title: 'Branch title input works via b and /branch, cancels cleanly, and /lines pairs titles with line IDs in both layouts',
    async run(tui) {
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: 'Fixture'};
          if (userText(request).includes('Compare')) return {text: 'Parser baseline ready.'};
          return {text: ANSWER};
        },
      });
      const scrollback = await tui.launch([], {cols: 120, rows: 36, waitForComposer: true});
      await scrollback.sendPrompt('Initial baseline');
      await scrollback.waitFor(ANSWER);
      await scrollback.sendPrompt('Compare the two parser versions.');
      await scrollback.waitFor('Parser baseline ready.');

      scrollback.send('/timeline');
      scrollback.key('Enter');
      await scrollback.waitFor('Timeline');
      scrollback.key('b');
      await scrollback.waitFor('Title (optional)');
      await scrollback.waitFor('Tab switch field · Enter open · Esc cancel');
      scrollback.paste('\nReport the first differing token.');
      await scrollback.waitFor('Report the first differing token.');
      scrollback.key('Tab');
      scrollback.send('Parser regression');
      await scrollback.waitFor('Parser regression');
      scrollback.key('Enter');
      await scrollback.waitFor(/⑂ Parser regression · [0-9a-f]{8}/);
      scrollback.key('Escape');
      await scrollback.waitForAbsent('Esc close');

      scrollback.send('/branch Verify the existing fixtures');
      await scrollback.waitFor('Title (optional)');
      scrollback.key('Enter');
      await scrollback.waitFor(/⑂ Verify the existing fixtures · [0-9a-f]{8}/);
      scrollback.key('Escape');
      await scrollback.waitForAbsent('Esc close');

      scrollback.send('/branch Cancelled line');
      await scrollback.waitFor('Title (optional)');
      scrollback.key('Tab');
      scrollback.send('Should not create');
      await scrollback.waitFor('Should not create');
      scrollback.key('Escape');
      await scrollback.waitForAbsent('Should not create');

      const inspectServer = async () => {
        const client = await rpc(path.join(tui.home, 'rust', 'daemon.sock'));
        try {
          assert(
            client.hello.features.includes('session.branch_create.title'),
            `daemon advertises session.branch_create.title: ${JSON.stringify(client.hello.features)}`,
          );
          const catalog = (await client.call('session.catalog', {limit: 5})).result;
          const sessionId = catalog.sessions[0]?.sessionId;
          assert(sessionId, `catalog lists the active session: ${JSON.stringify(catalog)}`);
          const directory = (await client.call('session.branches', {sessionId})).result;
          return {sessionId, directory, client};
        } catch (error) {
          client.stream.destroy();
          throw error;
        }
      };

      const {sessionId, directory, client} = await inspectServer();
      let titled;
      let untitled;
      try {
        assert.equal(
          directory.branches.length,
          3,
          `Esc cancel created no extra line: ${JSON.stringify(directory.branches.map((b) => [b.branchId, b.title]))}`,
        );
        titled = directory.branches.find((branch) => branch.title === 'Parser regression');
        untitled = directory.branches.find((branch) => branch.title === 'Verify the existing fixtures');
        assert(titled, `titled line persisted: ${JSON.stringify(directory.branches)}`);
        assert(untitled, `untitled line persisted: ${JSON.stringify(directory.branches)}`);
        assert(
          titled.branchPoint != null && untitled.branchPoint != null && titled.branchPoint < untitled.branchPoint,
          `b cuts before /branch: titled=${titled.branchPoint} untitled=${untitled.branchPoint}`,
        );
        const detail = (await client.call('session.branch.get', {sessionId, branchId: titled.branchId})).result;
        assert.equal(detail.title, 'Parser regression');
        const history = (await client.call('session.history', {sessionId, branchId: titled.branchId})).result;
        const firstPrompt = history.events.find((event) => event.type === 'input' && event.name === 'message')
          ?.data?.user?.content?.[0]?.text;
        assert.equal(
          firstPrompt,
          'Compare the two parser versions.\nReport the first differing token.',
          'multiline task body stays intact as the child line first input',
        );
      } finally {
        client.stream.destroy();
      }

      const titledShort = titled.branchId.slice(0, 8);
      const untitledShort = untitled.branchId.slice(0, 8);
      const assertLinesScreen = async (terminal, mode) => {
        terminal.send('/lines');
        terminal.key('Enter');
        await terminal.waitFor('Enter show');
        const panelRows = await waitUntil(
          () => {
            const lines = terminal.capture({join: false}).split('\n');
            const start = lines.findIndex((row) => row.includes('╭─ Lines '));
            const end = lines.findIndex((row, index) => index > start && row.includes('Enter show'));
            if (start < 0 || end < 0) return false;
            const panel = lines.slice(start, end + 1);
            const hasTitled = panel.some(
              (row) => row.includes('Parser regression') && row.includes(titledShort),
            );
            const hasUntitled = panel.some(
              (row) => row.includes('Verify the existing fixtures') && row.includes(untitledShort),
            );
            return hasTitled && hasUntitled ? panel : false;
          },
          {describe: `${mode} /lines panel pairing titles and short IDs`},
        );
        const titledRow = panelRows.find((row) => row.includes(titledShort));
        assert(
          titledRow && !titledRow.includes('Compare the two parser versions.'),
          `${mode} titled row prefers title over prompt: ${titledRow}`,
        );
        assert(
          !panelRows.some((row) => row.includes('Should not create') || row.includes('Cancelled line')),
          `${mode} /lines panel omits cancelled drafts:\n${panelRows.join('\n')}`,
        );
        terminal.key('Escape');
        await terminal.waitForAbsent('Enter show');
        terminal.key('Escape');
        terminal.key('Escape');
        await terminal.waitFor('Ask anything...');
      };

      await assertLinesScreen(scrollback, 'scrollback');
      await exitWith(scrollback);

      const fullscreen = await tui.launch(['--fullscreen', '--resume', sessionId], {
        cols: 120,
        rows: 36,
        waitForComposer: true,
      });
      await fullscreen.waitFor('Compare the two parser versions.');
      fullscreen.send('/branch Fullscreen check');
      await fullscreen.waitFor('Title (optional)');
      fullscreen.key('Tab');
      fullscreen.send('Fullscreen title');
      await fullscreen.waitFor('Fullscreen title');
      fullscreen.key('Escape');
      await fullscreen.waitForAbsent('Fullscreen title');

      await assertLinesScreen(fullscreen, 'fullscreen');
      const afterClient = await rpc(path.join(tui.home, 'rust', 'daemon.sock'));
      try {
        const afterDirectory = (await afterClient.call('session.branches', {sessionId})).result;
        assert.equal(afterDirectory.branches.length, 3, 'fullscreen Esc cancel created no extra line');
      } finally {
        afterClient.stream.destroy();
      }
      await exitWith(fullscreen);
    },
  },
  {
    name: 'streaming_status_reports_and_interrupts',
    area: 'runs',
    title: 'A streaming run reports its state and Escape interrupts it',
    async run(tui) {
      await tui.setup({
        respond: (request) =>
          (request.tools ?? []).length > 0 && userText(request).includes('slow')
            ? {text: 'slow answer. '.repeat(80), chunkSize: 8, chunkDelayMs: 120}
            : {text: ANSWER},
      });
      const terminal = await tui.launch([], {
        // The bar is suppressed inside tmux by default; turn it on to prove the
        // run draws it and takes it down again.
        env: {DIM_TERMINAL_PROGRESS: 'on'},
        waitForComposer: true,
      });
      const bar = (code) => `\u001b]9;4;${code}\u0007`;

      terminal.send('slow run');
      terminal.key('Enter');
      await terminal.waitFor('working…');
      await terminal.waitForRaw((raw) => raw.includes('state=working'), {describe: 'the working status'});
      await terminal.waitForRaw((raw) => raw.includes(bar('3')), {describe: 'the working progress bar'});

      terminal.key('Escape');
      await terminal.waitFor('User interrupted the run.');
      await terminal.waitFor('stopped');
      await terminal.untilComposer();
      await terminal.waitForRaw((raw) => /state=(idle|error)/.test(afterLastWorking(raw)), {
        describe: 'a settled status reported after the interrupted run',
      });
      await terminal.waitForRaw((raw) => raw.includes(bar('0')), {describe: 'the removed progress bar'});

      await exitWith(terminal);
      const raw = terminal.raw();
      assert(raw.includes('\u001b]7501;state=clear'), 'leaving clears the status record');
      assert(raw.includes(bar('3')), 'the run reports its work through OSC 9;4');
      assert(raw.includes(bar('0')), 'settling and leaving take the progress bar down');
      const last = raw.lastIndexOf('\u001b]9;4;');
      assert.equal(raw.slice(last, last + bar('0').length), bar('0'), 'no progress bar remains after exit');
    },
  },
  {
    name: 'composer_borders_match_in_scrollback_and_fullscreen',
    area: 'runs',
    title: 'Scrollback and fullscreen share the same composer border layout at 100 and 60 columns',
    async run(tui) {
      const USAGE = /\d+(?:\.\d+)?[KM]?\s*\/\s*128K/;
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          if (userText(request).includes('slow think')) {
            return {
              thinking: 'thinking about it '.repeat(60),
              text: 'Thinking done.',
              chunkSize: 4,
              chunkDelayMs: 120,
            };
          }
          return {text: ANSWER};
        },
      });

      const composerChrome = (terminal) => {
        const lines = terminal
          .capture({join: false})
          .split('\n')
          .map((line) => line.trimEnd())
          .filter(Boolean);
        const top = [...lines].reverse().find((line) => line.includes('╭') && line.includes('╮')) ?? '';
        const bottom = [...lines].reverse().find((line) => line.includes('╰') && line.includes('╯')) ?? '';
        const footer = [...lines].reverse().find((line) => line.includes('Workspace write')) ?? '';
        return {top, bottom, footer, lines};
      };

      const assertRunningChrome = (chrome, mode, cols) => {
        const ctx = `${mode} ${cols} cols:\n${chrome.lines.join('\n')}`;
        assert(chrome.top.includes('local / fixture-model'), `model on top border (${ctx})`);
        assert(!chrome.top.includes('thinking…'), `status not on top border (${ctx})`);
        assert(chrome.bottom.includes('thinking…'), `thinking status on bottom border (${ctx})`);
        assert(!chrome.bottom.includes('esc interrupt'), `no esc interrupt on bottom border (${ctx})`);
        assert(USAGE.test(chrome.bottom), `context usage on bottom border (${ctx})`);
        assert(chrome.footer.includes('Workspace write'), `permission preset on footer (${ctx})`);
        assert(!chrome.footer.includes('esc interrupt'), `no esc interrupt on footer (${ctx})`);
        assert(!chrome.footer.includes('(shift+tab to cycle)'), `no cycle hint on footer (${ctx})`);
        assert(!chrome.footer.includes('local / fixture-model'), `no model on footer (${ctx})`);
        assert(!USAGE.test(chrome.footer), `no usage on footer (${ctx})`);
      };

      for (const [mode, args] of [
        ['scrollback', []],
        ['fullscreen', ['--fullscreen']],
      ]) {
        const terminal = await tui.launch(args, {cols: 100, rows: 24, waitForComposer: true});

        // Complete one fast turn so the Session exists and context usage is shown.
        await terminal.sendPrompt('seed usage');
        await terminal.waitFor(ANSWER);
        await terminal.waitFor(USAGE, {describe: `${mode} context usage reading`});

        const idle = composerChrome(terminal);
        assert(idle.top.includes('local / fixture-model'), `${mode} idle top border carries model:\n${idle.top}`);
        assert(!idle.top.includes('thinking…') && !idle.top.includes('working…'), `${mode} idle top has no status`);
        assert(!idle.bottom.includes('thinking…') && !idle.bottom.includes('esc interrupt'), `${mode} idle bottom has no run status`);
        assert(USAGE.test(idle.bottom), `${mode} idle bottom carries context usage:\n${idle.bottom}`);
        assert(!idle.footer.includes('local / fixture-model') && !USAGE.test(idle.footer), `${mode} idle footer keeps only permission:\n${idle.footer}`);

        if (mode === 'scrollback') {
          terminal.send('!');
          await terminal.waitFor('! shell mode');
          const shellChrome = composerChrome(terminal);
          assert(
            shellChrome.top.includes('! shell mode') && shellChrome.top.includes('local / fixture-model'),
            `shell mode keeps top-border title beside model:\n${shellChrome.top}`,
          );
          terminal.key('BSpace');
          await terminal.waitForAbsent('! shell mode');
        }

        terminal.send('slow think');
        terminal.key('Enter');
        await terminal.waitFor('thinking…');
        assertRunningChrome(composerChrome(terminal), mode, 100);

        // Shrink to 60 columns while the slow-thinking turn is running.
        terminal.resize(60, 24);
        const deadline = Date.now() + 20_000;
        let narrow = null;
        for (;;) {
          const chrome = composerChrome(terminal);
          const widest = Math.max(0, ...chrome.lines.map((line) => line.length));
          if (
            chrome.top.trimEnd().endsWith('╮') &&
            chrome.bottom.trimEnd().endsWith('╯') &&
            chrome.top.includes('local / fixture-model') &&
            chrome.bottom.includes('thinking…') &&
            USAGE.test(chrome.bottom)
          ) {
            narrow = chrome;
            break;
          }
          if (Date.now() >= deadline) {
            throw new Error(
              `${mode} did not repaint unified composer at 60 cols within 20000ms (widest ${widest})\n${chrome.lines.join('\n')}`,
            );
          }
          await sleep(100);
        }
        assertRunningChrome(narrow, mode, 60);

        terminal.key('Escape');
        await terminal.waitFor('stopped');
        await terminal.untilComposer();
        await exitWith(terminal);
      }
    },
  },
  {
    name: 'fullscreen_copy_steered_image',
    area: 'input-queue',
    title: 'Copying a steered input restores its original image and stored file on paste',
    async run(tui) {
      const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC';
      const turns = [];
      await tui.setup({
        config: {tuiDefaultSendMode: 'queue'},
        respond(request) {
          if (!request.tools?.length) return {text: 'Title'};
          turns.push(lastMessage(request).content);
          return turns.length === 1
            ? {text: 'Waiting. '.repeat(50), chunkSize: 8, chunkDelayMs: 100}
            : {text: ANSWER};
        },
      });
      const terminal = await tui.launch(['--fullscreen'], {
        cols: 90, rows: 36, waitForComposer: true, env: {SSH_TTY: '/fixture/tty'},
      });
      terminal.send('Start a turn');
      terminal.key('Enter');
      await terminal.waitFor('working…');
      const client = await rpc(path.join(tui.home, 'rust', 'daemon.sock'));
      try {
        const [{sessionId}] = (await client.call('session.summaries', {})).result;
        const photo = path.join(tui.root, 'photo.png');
        const notes = path.join(tui.root, 'notes.txt');
        fs.writeFileSync(photo, Buffer.from(png, 'base64'));
        fs.writeFileSync(notes, 'original notes');
        const {result: image} = await client.call('attachment.import', {sessionId, path: photo, image: true});
        const {result: file} = await client.call('attachment.import', {sessionId, path: notes, image: false});
        const queued = await client.call('session.submit', {sessionId, mode: 'queue', user: {content: [
          {type: 'text', text: 'Review this'},
          {type: 'image', source: image.image},
          {type: 'attachment', text: `[notes.txt](${file.path})`, name: 'notes.txt',
            fileId: file.attachmentId, bytes: file.bytes},
        ]}});
        assert.ok(queued.result, JSON.stringify(queued.error));
      } finally {
        client.stream.destroy();
      }
      await terminal.waitFor('Queue (1)');
      terminal.send('/queue');
      terminal.key('Enter');
      await terminal.waitFor('Held · awaiting application');
      terminal.key('Enter');
      await terminal.waitFor('No queued messages.');
      terminal.key('Escape');
      await terminal.waitFor(ANSWER);
      await terminal.waitFor('Command Palette');
      terminal.key('Escape');
      terminal.key('Escape');
      await terminal.waitFor('[Copy]');
      const rows = terminal.capture({join: false}).split('\n');
      const y = rows.findLastIndex(row => row.includes('[Copy]')) + 1;
      assert(y > 0);
      const x = rows[y - 1].indexOf('[Copy]') + 3;
      const offset = terminal.raw().length;
      terminal.bytes(Buffer.from(`\x1b[<0;${x};${y}M\x1b[<0;${x};${y}m`));
      const copied = () => terminal.raw().slice(offset).match(/\]52;c;([A-Za-z0-9+/=]+)\x07/);
      await waitUntil(copied, {describe: 'the steered message clipboard request'});
      const text = Buffer.from(copied()[1], 'base64').toString();
      assert.equal(text, 'Review this\n[Image #1]\n[notes.txt]');
      const count = turns.length;
      terminal.send('Again: ');
      terminal.paste(text.replaceAll('\n', '\r'));
      await terminal.waitFor('Again: Review this');
      terminal.key('Enter');
      await waitUntil(() => turns.length > count, {describe: 'the resubmitted input'});
      assert.equal(turns.at(-1).find(part => part.type === 'image_url')?.image_url.url,
        'data:image/png;base64,' + png);
      const inspect = await rpc(path.join(tui.home, 'rust', 'daemon.sock'));
      try {
        const [{sessionId}] = (await inspect.call('session.summaries', {})).result;
        const sources = await inspect.call('session.sources', {sessionId, branchId: 'main'});
        assert.ok(sources.result, JSON.stringify(sources.error));
        const files = sources.result.items.filter(item => item.name === 'notes.txt');
        assert.equal(new Set(files.map(item => item.eventId)).size, 3, 'queued, steered and resubmitted');
        assert.equal(new Set(files.map(item => item.fileId)).size, 1);
      } finally {
        inspect.stream.destroy();
      }
      await exitWith(terminal);
    },
  },
  {
    name: 'queue_holds_steers_and_deletes',
    area: 'input-queue',
    title: 'Queued input is held during a run, deleted, and steered through the panel',
    async run(tui) {
      await tui.setup({
        config: {tuiDefaultSendMode: 'queue'},
        respond: (request) =>
          (request.tools ?? []).length > 0 && userText(request).includes('slow')
            ? {text: 'slow answer. '.repeat(120), chunkSize: 8, chunkDelayMs: 150}
            : {text: ANSWER},
      });
      const terminal = await tui.launch([], {waitForComposer: true});

      terminal.send('slow run');
      terminal.key('Enter');
      await terminal.waitFor('working…');

      terminal.send('first follow-up');
      terminal.key('Enter');
      await terminal.waitFor('Queue (1)');
      await terminal.waitFor('Held · first follow-up');
      terminal.send('second follow-up');
      terminal.key('Enter');
      await terminal.waitFor('Queue (2)');
      await terminal.waitFor('Held · second follow-up');

      terminal.send('/queue');
      terminal.key('Enter');
      await terminal.waitFor('Held · awaiting application', {describe: 'the queue panel'});
      // The panel replaces the queue strip, so its own row text is the
      // deletion's barrier: the strip's `Held · …` form is already gone.
      terminal.key('x');
      await terminal.waitForAbsent('first follow-up');
      assert(
        terminal.capture().includes('second follow-up'),
        'the deletion leaves the other held row selected',
      );
      terminal.key('Enter');
      await terminal.waitFor('No queued messages.', {describe: 'the emptied queue'});
      assert(!terminal.capture().includes('Enter steer'), 'an empty queue offers no steer or delete');
      await terminal.waitFor('┃ second follow-up', {history: true});
      assert(
        !terminal.capture({history: true}).includes('┃ first follow-up'),
        'a deleted message never enters the transcript',
      );
      terminal.key('Escape');
      await terminal.waitForAbsent('Queue');
      terminal.key('Escape');
      terminal.key('Escape');
      await terminal.untilComposer();

      await terminal.waitForAbsent('working…', {timeout: 40_000});
      await exitWith(terminal);
    },
  },
  {
    name: 'approval_panel_allows_one_command',
    area: 'approvals',
    title: 'The permission panel allows one command and its output returns to the model',
    async run(tui) {
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          if (lastMessage(request).role === 'tool') return {text: 'The command printed fixture-ok.'};
          return {toolCalls: [{name: 'exec', arguments: {command: 'echo fixture-ok'}}]};
        },
      });
      const terminal = await tui.launch([], {waitForComposer: true});

      terminal.send('run it');
      terminal.key('Enter');
      await terminal.waitFor('Permission required');
      await terminal.waitFor('echo fixture-ok');
      await terminal.waitFor('Allow once');
      await terminal.waitForRaw((raw) => raw.includes('state=blocked:kind=permission'), {
        describe: 'the blocked status',
      });

      terminal.key('y');
      await terminal.waitFor('Ran 1 command');
      await terminal.waitFor('The command printed fixture-ok.');
      await terminal.untilComposer();

      const turn = await waitForRequest(tui.model, (request) => lastMessage(request).role === 'tool', {
        describe: 'the tool result request',
      });
      assert(
        String(lastMessage(turn.body).content).includes('fixture-ok'),
        'the tool output reaches the model',
      );

      await exitWith(terminal);
    },
  },
  ...['scrollback', 'fullscreen'].map((mode) => ({
    name: `${mode}_ctrl_p_opens_commands_and_ctrl_o_toggles_details`,
    area: 'keys',
    title: 'Ctrl+P opens the palette and Ctrl+O expands and collapses tool and thinking details',
    async run(tui) {
      await tui.setup({
        config: {permission: 'full-access'},
        respond: (request) => {
          if (lastMessage(request).role === 'tool') return {text: ANSWER};
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          return {
            thinking: 'Check the fixture before running both commands.',
            toolCalls: [
              {name: 'exec', arguments: {command: 'echo first-command', title: 'First command'}},
              {name: 'exec', arguments: {command: 'echo second-command', title: 'Second command'}},
            ],
          };
        },
      });
      const terminal = await tui.launch(mode === 'fullscreen' ? ['--fullscreen'] : [], {
        waitForComposer: true,
      });

      terminal.send('run both');
      terminal.key('Enter');
      await terminal.waitFor('Ran 2 commands', {history: true});
      assert(
        !terminal.capture({history: true}).includes('echo first-command'),
        'the collapsed batch hides its commands',
      );
      await terminal.untilComposer();

      terminal.key('C-o');
      await terminal.waitFor('$ echo first-command', {history: true});
      await terminal.waitFor('$ echo second-command', {history: true});
      terminal.key('C-o');
      await terminal.waitForAbsent('$ echo first-command');

      terminal.key('C-p');
      await terminal.waitFor(/Commands|Suggestions|Command Palette/);
      terminal.key('C-o');
      assert(
        !terminal.capture().includes('$ echo first-command'),
        'Ctrl+O does nothing while the palette is open',
      );
      terminal.key('Escape');
      await terminal.untilComposer();
      await exitWith(terminal);
    },
  })),
  ...['scrollback', 'fullscreen'].map((mode) => ({
    name: `${mode}_dollar_opens_the_skill_picker`,
    area: 'skills',
    title: '$ opens a Skills-only picker without replacing the draft',
    async run(tui) {
      await tui.setup({
        files: {
          '.agents/skills/review-flow/SKILL.md': '---\nname: review-flow\ndescription: Review a draft\n---\nFollow the review flow.',
          '.agents/skills/review-note/SKILL.md': '---\nname: review-note\ndescription: Review a note\n---\nRead the selected review note.',
        },
        respond: () => ({text: ANSWER}),
      });
      const args = ['--cwd', path.join(tui.root, 'workspace')];
      if (mode === 'fullscreen') args.push('--fullscreen');
      const terminal = await tui.launch(args, {waitForComposer: true});

      terminal.send('$');
      await terminal.waitFor('Review a draft');
      await terminal.waitFor('Review a note');
      const picker = terminal.capture();
      assert.match(picker, /\sreview-flow\s+Review a draft/);
      assert.match(picker, /\sreview-note\s+Review a note/);
      assert(!/\s\/new\s/.test(picker), 'the list has no slash commands');
      terminal.send('draft');
      await terminal.waitFor('No matches');
      terminal.key('Enter');
      assert(await settleWithout(tui.model, (request) => userText(request).includes('$draft')), 'Enter does not send an unmatched query');
      assert.match(terminal.capture(), /\$draft\b/, 'Enter keeps an unmatched query');
      terminal.key('Escape');
      await terminal.waitForAbsent('No matches');
      await terminal.waitFor('$draft');
      terminal.key('C-u');

      terminal.send('$review-');
      await terminal.waitFor('Review a note');
      terminal.key('Down', 'Enter');
      terminal.send('check this note');
      await terminal.waitFor('/skill:review-note check this note');
      terminal.key('C-c');
      await terminal.untilComposer();

      terminal.send('准备  after');
      terminal.paste('\nfirst\nsecond\nthird');
      await terminal.waitFor('[... 4 lines]');
      terminal.key('Home', 'Right', 'Right', 'Right');
      terminal.send('$review-n');
      await terminal.waitFor('Review a note');
      assert.match(terminal.capture(), /准备 \$review-n after.*\[\.\.\. 4 lines\]/);
      terminal.key('Escape');
      await terminal.waitForAbsent('Review a note');
      terminal.send('!');
      await terminal.waitFor('准备 $review-n! after');
      terminal.key(...Array('$review-n!'.length).fill('BSpace'));
      terminal.send('$review-n');
      await terminal.waitFor('Review a note');
      terminal.key('Tab');
      await terminal.waitFor('准备 /skill:review-note after');
      await terminal.waitFor('[... 4 lines]');
      assert.equal(turnRequests(tui.model).length, 0, 'completing the Skill does not send');
      terminal.key('Enter');
      const turn = await waitForRequest(tui.model, (request) => request.tools?.length && userText(request).includes('准备 /skill:review-note after'));
      assert(userText(turn.body).includes('Read the selected review note.'), 'the submitted reference loads the selected Skill');
      const paste = /\[Pasted text: (.+?\/paste\.txt) \(4 lines\)\]/.exec(userText(turn.body));
      assert(paste, 'the submitted draft keeps the paste attachment');
      assert.equal(fs.readFileSync(paste[1], 'utf8'), '\nfirst\nsecond\nthird');
      await terminal.waitFor(ANSWER);
      await terminal.untilComposer();

      terminal.send('literal$');
      await terminal.waitFor('literal$');
      assert(!terminal.capture().includes('Tab / Enter complete'), 'word-internal $ stays literal');
      terminal.key('C-a');
      terminal.send('_');
      await terminal.waitFor('_literal$');
      terminal.key('End');
      terminal.send(' /tmp/notes.md');
      await terminal.waitFor('_literal$ /tmp/notes.md');
      assert(!terminal.capture().includes('start a new session'), 'mid-draft / does not open commands');

      terminal.key('C-u');
      terminal.paste('$review-note');
      terminal.key('Enter');
      await waitForRequest(tui.model, (request) => request.tools?.length && userText(request) === '$review-note');
      await terminal.untilComposer();
      terminal.send('$ draft');
      await terminal.waitFor('$ draft');
      terminal.key('Home', 'Up');
      await terminal.waitForAbsent('$ draft');
      assert(!terminal.capture().includes('Tab / Enter complete'), 'history recall does not open the Skill picker');
      const after = tui.model.requests.length;
      terminal.key('Enter');
      await waitForRequest(tui.model, (request) => request.tools?.length && userText(request) === '$review-note', {after});
    },
  })),
  ...['scrollback', 'fullscreen'].map((mode) => ({
    name: `${mode}_skill_draft_at_home_and_over_a_question`,
    area: 'skills',
    title: 'A Skill completes at Home and keeps the task draft in focus over a question',
    async run(tui) {
      await tui.setup({
        files: {
          '.agents/skills/review-demo/SKILL.md': '---\nname: review-demo\ndescription: Review a draft\n---\nUse the fixture reviewer.',
        },
        respond: (request) => {
          if (lastMessage(request).role === 'user' && userText(request).includes('ask before review')) {
            const question = {header: 'Review', question: 'Which draft?', options: [{label: 'First'}, {label: 'Second'}]};
            return {toolCalls: [{name: 'ask_user', arguments: {questions: [question]}}]};
          }
          return {text: ANSWER};
        },
      });
      const args = ['--cwd', path.join(tui.root, 'workspace')];
      if (mode === 'fullscreen') args.push('--fullscreen');
      const terminal = await tui.launch(args, {waitForComposer: true});
      terminal.send('/review-de');
      await terminal.waitFor('Tab / Enter complete');
      terminal.key('Enter');
      terminal.send('ask before review');
      await terminal.waitFor('/skill:review-demo ask before review');
      assert.equal(turnRequests(tui.model).length, 0);
      terminal.key('Enter');
      await terminal.waitFor('Which draft?');
      for (const finish of ['Escape', 'Enter']) {
        terminal.send('/skills');
        terminal.key('Enter');
        await terminal.waitFor('Enter use');
        terminal.send('review-demo');
        await terminal.waitFor('> review-demo');
        terminal.key('Enter');
        terminal.key('Home');
        terminal.send('check the draft ');
        await terminal.waitFor('check the draft /skill:review-demo');
        terminal.key('C-p');
        await terminal.waitFor('/new');
        terminal.key('Escape');
        await terminal.waitFor('check the draft /skill:review-demo');
        terminal.send('after restore');
        await terminal.waitFor('check the draft /skill:review-demo after restore');
        assert.equal(turnRequests(tui.model).length, 1);
        terminal.key(finish);
        await terminal.waitFor('Which draft?');
      }
      terminal.key('Down', 'Enter');
      await terminal.waitFor('Review your answers');
      terminal.key('Enter');
      await waitForRequest(tui.model, (request) => request.messages?.some((m) => m.role === 'tool' && JSON.stringify(m.content).includes('Second')));
      await waitForRequest(tui.model, (request) => request.messages?.some((m) => m.role === 'user' && JSON.stringify(m.content).includes('check the draft /skill:review-demo after restore')));
      await terminal.waitFor(ANSWER);
      terminal.send('/new');
      terminal.key('Enter');
      await terminal.waitFor('─ new session ─');
      await terminal.untilComposer();
      terminal.send('/review-de');
      await terminal.waitFor('Tab / Enter complete');
      terminal.key('Tab');
      terminal.send('back at home');
      await terminal.waitFor('/skill:review-demo back at home');
    },
  })),
  ...['scrollback', 'fullscreen'].map((mode) => ({
    name: `${mode}_question_arrives_during_completion`,
    area: 'skills',
    title: 'A later question does not take the keys from a command or Skill draft',
    async run(tui) {
      let gate;
      let turn;
      await tui.setup({
        files: {'.agents/skills/review-demo/SKILL.md': '---\nname: review-demo\ndescription: Review a draft\n---\nReview.'},
        respond: async (request) => {
          if (!request.tools?.length) return {text: ANSWER};
          if (lastMessage(request).role === 'tool') return {text: `Recorded ${turn}`};
          await gate.promise;
          return {toolCalls: [{name: 'ask_user', arguments: {questions: [{header: 'Pick', question: `Choose for ${turn}`, options: [{label: 'One'}, {label: 'Two'}]}]}}]};
        },
      });
      const args = ['--cwd', path.join(tui.root, 'workspace')];
      if (mode === 'fullscreen') args.push('--fullscreen');
      const terminal = await tui.launch(args, {waitForComposer: true});
      for (turn of ['command', 'skill row', 'dollar skill row', 'skill draft']) {
        gate = Promise.withResolvers();
        terminal.send(`ask about ${turn}`);
        terminal.key('Enter');
        await waitForRequest(tui.model, (r) => r.tools?.length && userText(r).includes(`ask about ${turn}`));
        terminal.send(turn === 'command' ? '/goal' : turn === 'dollar skill row' ? '$review-de' : '/review-de');
        await terminal.waitFor(turn === 'command' ? 'follow or change' : 'Tab / Enter complete');
        if (turn === 'skill draft') {
          terminal.key('Enter', 'Home');
          terminal.send('before ');
          await terminal.waitFor('before /skill:review-demo');
        }
        gate.resolve();
        await terminal.waitFor('answer required');
        if (turn !== 'skill draft') terminal.key(turn === 'command' ? 'Tab' : 'Enter');
        if (turn.endsWith('skill row')) terminal.key('Home');
        terminal.send('keep typing');
        await terminal.waitFor(turn === 'command' ? '/goal keep typing' : `${turn === 'skill draft' ? 'before ' : ''}keep typing/skill:review-demo`);
        terminal.key('Escape');
        await terminal.waitFor(`Choose for ${turn}`);
        terminal.key('Down', 'Enter', 'Enter');
        await terminal.waitFor(`Recorded ${turn}`);
        assert(userText(turnRequests(tui.model).at(-1).body).includes('Two'));
      }
    },
  })),
  {
    name: 'question_panel_answer_reaches_the_next_request',
    area: 'approvals',
    title: 'A question is answered in the panel and the answer reaches the model',
    async run(tui) {
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          if (lastMessage(request).role === 'tool') return {text: 'The answer was recorded.'};
          return {
            toolCalls: [
              {
                name: 'ask_user',
                arguments: {
                  questions: [
                    {
                      header: 'Fixture choice',
                      question: 'Which fixture should I use?',
                      options: [{label: 'Option A'}, {label: 'Option B'}],
                    },
                  ],
                },
              },
            ],
          };
        },
      });
      const terminal = await tui.launch([], {waitForComposer: true});

      terminal.send('ask me');
      terminal.key('Enter');
      await terminal.waitFor('Which fixture should I use?');
      await terminal.waitFor('Option A');
      await terminal.waitForRaw((raw) => raw.includes('state=blocked:kind=question'), {
        describe: 'the blocked question status',
      });
      // Opening `/` over a question restores the composer with `answer required` on its bottom border.
      terminal.send('/');
      await terminal.waitFor('answer required');
      terminal.key('Escape');
      await terminal.waitFor('Option A');

      terminal.key('Down');
      terminal.key('Enter');
      await terminal.waitFor('Review your answers');
      terminal.key('Enter');
      await terminal.waitFor('The answer was recorded.');
      await terminal.untilComposer();

      const turn = await waitForRequest(tui.model, (request) => lastMessage(request).role === 'tool', {
        describe: 'the answered question request',
      });
      assert(
        String(lastMessage(turn.body).content).includes('Option B'),
        `the chosen answer reaches the model: ${lastMessage(turn.body).content}`,
      );

      await exitWith(terminal);
    },
  },
  {
    name: 'background_task_row_and_tasks_panel',
    area: 'tasks',
    title: 'A background command shows a task row and the tasks panel can stop it',
    async run(tui) {
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          if (lastMessage(request).role === 'tool') return {text: 'Started the fixture task.'};
          return {
            toolCalls: [
              {
                name: 'exec',
                arguments: {command: 'sleep 30', runInBackground: true, title: 'Fixture background work'},
              },
            ],
          };
        },
      });
      const terminal = await tui.launch([], {waitForComposer: true});

      terminal.send('task please');
      terminal.key('Enter');
      await terminal.waitFor('Permission required');
      terminal.key('a');
      await terminal.waitFor('✓ Fixture background work · sleep');
      await terminal.waitFor('Started the fixture task.');
      await terminal.waitForAbsent('working…');
      const chip = /^ *([\u2801-\u28ff]) 1 task\b/m;
      const first = (await terminal.waitFor(chip)).match(chip)[1];
      await waitUntil(() => {
        const mark = terminal.capture().match(chip)?.[1];
        return mark && mark !== first;
      }, {describe: 'the silent background task spinner advancing'});

      terminal.send('/tasks');
      terminal.key('Enter');
      await terminal.waitFor('╭─ Background tasks');
      await terminal.waitFor('command · Running');
      terminal.key('x');
      await terminal.waitFor('command · Cancelled');
      terminal.key('Escape');
      await terminal.waitForAbsent('╭─ Background tasks');
      await terminal.waitForAbsent(' 1 task');
      assert(!chip.test(terminal.capture({history: true})));
      terminal.key('Escape');
      terminal.key('Escape');
      await terminal.untilComposer();

      await exitWith(terminal);
    },
  },
  {
    name: 'activity_chips_open_the_tasks_list',
    area: 'tasks',
    title: 'Fullscreen chip clicks open the list and preserve the draft; scrollback opens the list above the composer',
    async run(tui) {
      const ticker = (name) => `for i in $(seq 1 60); do echo tick-${name}-$i; sleep 1; done`;
      await tui.setup({
        respond: (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          if (lastMessage(request).role === 'tool') return {text: 'Started both tickers.'};
          return {
            toolCalls: [
              {name: 'exec', arguments: {command: ticker('a'), runInBackground: true, title: 'Ticker A'}},
              {name: 'exec', arguments: {command: ticker('b'), runInBackground: true, title: 'Ticker B'}},
            ],
          };
        },
      });
      const start = async (terminal) => {
        terminal.send('start two tickers');
        terminal.key('Enter');
        const pending = new Set(['a', 'b']);
        while (pending.size > 0) {
          const names = [...pending].join('');
          const screen = await terminal.waitFor(new RegExp(`Permission required[\\s\\S]*echo tick-[${names}]-`));
          const panel = screen.slice(screen.lastIndexOf('Permission required'));
          pending.delete(panel.match(new RegExp(`echo tick-([${names}])-`))[1]);
          terminal.key('y');
        }
        await terminal.waitFor('Started both tickers.');
        await terminal.waitFor(' 2 tasks');
      };

      const full = await tui.launch(['--fullscreen'], {waitForComposer: true, cols: 140, rows: 40});
      await start(full);
      const cellOf = (text) => {
        const lines = full.capture({join: false}).split('\n');
        const index = lines.findLastIndex((line) => line.includes(text));
        assert(index !== -1, `pane missing ${text}\n${lines.join('\n')}`);
        return {col: lines[index].indexOf(text) + 1, row: index + 1};
      };
      const click = ({col, row}) => {
        full.bytes(Buffer.from(`\u001b[<0;${col};${row}M`, 'utf8'));
        full.bytes(Buffer.from(`\u001b[<0;${col};${row}m`, 'utf8'));
      };
      full.send('keep this draft');
      await full.waitFor('keep this draft');

      const label = cellOf('2 tasks');
      const chip = {...label, col: label.col - 2};
      click(chip);
      await full.waitFor('╭─ Background tasks');
      const list = full.capture({join: false}).split('\n');
      const title = list.find((line) => line.includes('╭─ Background tasks'));
      assert(title.indexOf('╭') > 15 && !title.slice(0, title.indexOf('╭')).includes('│'), list.join('\n'));
      assert(list.some((line) => line.includes('Ticker A')) && list.some((line) => line.includes('Ticker B')), list.join('\n'));
      assert.deepEqual(cellOf('2 tasks'), label);
      const a = cellOf('Ticker A');
      const b = cellOf('Ticker B');
      const mouse = (button, {col, row}, release = false) =>
        full.bytes(Buffer.from(`\x1b[<${button};${col};${row}${release ? 'm' : 'M'}`));
      mouse(0, a);
      mouse(32, b);
      mouse(0, a, true);
      mouse(0, a);
      mouse(0, b, true);
      click(cellOf('╭─ Background tasks'));
      click({col: a.col, row: a.row - 1});
      click({col: 1, row: a.row});
      const taskLine = full.capture({join: false}).split('\n')[b.row - 1];
      const taskLeft = taskLine.lastIndexOf('│', b.col - 2);
      const taskBorder = taskLine.indexOf('│', b.col - 1);
      assert(taskLine[taskBorder - 1] === ' ', 'the task row has interior padding');
      click({col: taskBorder, row: b.row});
      const taskBody = taskLine.slice(taskLeft + 1, taskBorder);
      const firstContent = taskLeft + 1 + taskBody.length - taskBody.trimStart().length;
      const contentEnd = taskLine.slice(0, taskBorder).trimEnd().length;
      assert(taskLine[firstContent - 1] === ' ' && taskLine[contentEnd] === ' ', 'content has adjacent blank cells');
      click({col: firstContent, row: b.row});
      click({col: contentEnd + 1, row: b.row});
      await sleep(150);
      assert(full.capture().includes('╭─ Background tasks'), 'drag, mismatched release, border, blank rows and same-row padding do not open details');
      for (const col of [firstContent + 1, contentEnd]) {
        click({col, row: b.row});
        await full.waitFor('╭─ Ticker B');
        full.key('Escape');
        await full.waitFor('╭─ Background tasks');
      }
      click(b);
      await full.waitFor('╭─ Ticker B');
      await full.waitFor(/tick-b-\d+/);
      full.key('Escape');
      await full.waitFor('╭─ Background tasks');
      full.send('Ticker B');
      await full.waitFor('> Ticker B');
      click(chip);
      full.key('Enter');
      await full.waitFor('╭─ Ticker B');
      await full.waitFor('x stop command · Esc back');
      assert(!full.capture().includes(' 2 tasks'));
      await full.waitFor(/tick-b-\d+/);
      const first = Number(full.capture().match(/tick-b-(\d+)/g).at(-1).split('-').at(-1));
      await full.waitFor(new RegExp(`tick-b-${first + 1}\\b`), {describe: 'the next live output line'});
      full.key('Escape');
      await full.waitFor('> Ticker B');
      full.key('Escape');
      await full.waitFor('Ticker A');
      full.key('Escape');
      await full.waitForAbsent('╭─ Background tasks');
      await full.waitFor('keep this draft');
      await full.waitFor(' 2 tasks');
      for (let index = 0; index < 'keep this draft'.length; index += 1) full.key('BSpace');
      await full.untilComposer();
      await exitWith(full);

      const scroll = await tui.launch([], {waitForComposer: true, cols: 100, rows: 32});
      await start(scroll);
      const statusRow = scroll.capture({join: false}).split('\n').findIndex((line) => line.includes(' 2 tasks'));
      scroll.bytes(Buffer.from(`\u001b[<0;3;${statusRow + 1}M\u001b[<0;3;${statusRow + 1}m`));
      assert(!scroll.capture().includes('╭─ Background tasks'));
      scroll.send('/tasks');
      scroll.key('Enter');
      await scroll.waitFor('╭─ Background tasks');
      const inline = scroll.capture({join: false}).split('\n');
      const panel = inline.findIndex((line) => line.includes('╭─ Background tasks'));
      const composer = inline.findLastIndex((line) => line.includes('› Ask anything'));
      assert(panel >= 0 && panel < composer, inline.join('\n'));
      assert(!inline.some((line) => line.includes(' 2 tasks')), inline.join('\n'));
      scroll.key('Enter');
      await scroll.waitFor('x stop command · Esc back');
      await scroll.waitFor(/tick-[ab]-\d+/);
      scroll.key('Escape');
      await scroll.waitFor('╭─ Background tasks');
      scroll.key('Escape');
      await scroll.waitForAbsent('╭─ Background tasks');
      scroll.key('Escape');
      scroll.key('Escape');
      await scroll.untilComposer();
      await exitWith(scroll);
    },
  },
  {
    name: 'loop_chip_follows_the_shown_branch',
    area: 'tasks',
    title: 'A live loop follows the shown branch, and the fullscreen chip prints the existing report',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch(['--fullscreen'], {waitForComposer: true, cols: 105, rows: 36});
      const command = (text) => {
        terminal.send(text);
        terminal.key('Enter');
      };
      command('Start this session');
      await terminal.waitFor(ANSWER);
      command('/loop 10m Watch the build');
      await terminal.waitFor('↻ 1 loop');

      command('/branch Side observation');
      await terminal.waitFor('Side observation');
      command('/lines');
      await terminal.waitFor('Enter show');
      terminal.key('Home', 'Down', 'Enter');
      await terminal.waitFor(/⑂.*Side observation/);
      await terminal.waitForAbsent('↻ 1 loop');
      command('/loop ');
      await terminal.waitFor(/No loop on (?!main\.)[^ .]+\./);

      command('/lines');
      await terminal.waitFor('Enter show');
      terminal.key('Home', 'Enter');
      await terminal.waitFor('↻ 1 loop');
      terminal.send('keep draft');
      await terminal.waitFor('keep draft');
      const lines = terminal.capture({join: false}).split('\n');
      const index = lines.findIndex((line) => line.includes('↻ 1 loop'));
      assert(index >= 0, lines.join('\n'));
      const mouse = `\x1b[<0;${lines[index].indexOf('↻ 1 loop') + 1};${index + 1}`;
      terminal.bytes(Buffer.from(`${mouse}M${mouse}m`));
      await terminal.waitFor('Loops on main (1):');
      assert(terminal.capture().includes('keep draft'));
      assert(!terminal.capture().includes('╭─ Background tasks'));
      for (const _ of 'keep draft') terminal.key('BSpace');

      command('/loop stop');
      await terminal.waitFor(/Loop \S+ stopped\./);
      await terminal.waitForAbsent('↻ 1 loop');
      command('/loop ');
      await terminal.waitFor(/stopped round \d+.*Watch the build/);
      await exitWith(terminal);
    },
  },
  {
    name: 'member_conversation_and_stop_all',
    area: 'members',
    title: 'The Subagents chip preselects the member without hiding commands; x and stop-all honor their scopes',
    async run(tui) {
      const assignment = 'MEMBER-TASK: inspect the fixture workspace';
      const hasInput = (request, tag, text) => request.messages?.some((message) =>
        message.role === 'user' && typeof message.content === 'string' &&
        message.content.startsWith(`<${tag} `) && message.content.includes(text));
      await tui.setup({
        respond: (request) => {
          if (hasInput(request, 'dim-agent-report', 'Status: cancelled.')) {
            return {text: 'Noted the cancellation.'};
          }
          if (hasInput(request, 'dim-agent-message', assignment)) {
            return {text: 'member working line. '.repeat(60), chunkSize: 6, chunkDelayMs: 250};
          }
          if (lastMessage(request).role === 'tool') return {text: 'The work was started.'};
          if (request.tools?.length && userText(request) === 'start background command') {
            return {toolCalls: [{name: 'exec', arguments: {
              command: 'sleep 180', runInBackground: true, title: 'Keep command running',
            }}]};
          }
          if (!request.tools?.length || userText(request) !== 'delegate-member-task') return {text: ANSWER};
          return {
            toolCalls: [
              {
                name: 'agent',
                arguments: {
                  action: 'request',
                  title: 'Fixture member task',
                  prompt: assignment,
                  profile: {
                    name: 'fixture-member',
                    description: 'A fixture member',
                    systemPrompt: 'You are the fixture member.',
                    tools: [],
                  },
                },
              },
            ],
          };
        },
      });
      const terminal = await tui.launch(['--fullscreen'], {waitForComposer: true, cols: 140, rows: 40});

      terminal.send('start background command');
      terminal.key('Enter');
      await terminal.waitFor('Permission required');
      await terminal.waitFor('sleep 180');
      terminal.key('y');
      await terminal.waitFor(' 1 task');

      terminal.send('delegate-member-task');
      terminal.key('Enter');
      await terminal.waitFor('Permission required');
      await terminal.waitFor('Tool `agent` requires approval');
      terminal.key('y');
      await terminal.waitFor(' 1 subagent');

      const lines = terminal.capture({join: false}).split('\n');
      const chip = lines.findIndex((line) => line.includes(' 1 subagent'));
      assert(chip >= 0, lines.join('\n'));
      const mouse = `\x1b[<0;${lines[chip].indexOf('1 subagent') - 1};${chip + 1}`;
      terminal.bytes(Buffer.from(`${mouse}M${mouse}m`));
      await terminal.waitFor('╭─ Background tasks');
      await terminal.waitFor(/Keep command running\s+command · Running/);
      await terminal.waitFor('agent · fixture-member · Running');
      const taskRows = terminal.capture({join: false}).split('\n');
      const memberRow = taskRows.findIndex((line) => line.includes('agent · fixture-member · Running'));
      const memberMouse = `\x1b[<0;${taskRows[memberRow].indexOf('agent ·') + 1};${memberRow + 1}`;
      terminal.bytes(Buffer.from(`${memberMouse}M${memberMouse}m`));
      await terminal.waitFor('Read-only: you can watch this agent or stop it.');
      await waitForRequest(tui.model, (request) => hasInput(request, 'dim-agent-message', assignment), {
        describe: 'the assignment in the member model request',
      });
      await terminal.waitFor('member working line.');
      await terminal.waitFor(/Context (?:[\d.KM]+ \/ 128K \(\d+%\)|unavailable until the model answers|available after the next model request)/);
      terminal.key('Escape');
      await terminal.waitFor('╭─ Background tasks');
      terminal.key('x');
      await terminal.waitFor(/Fixture member task\s+agent · fixture-member · Cancelled/);
      await terminal.waitFor(/Keep command running\s+command · Running/);
      await terminal.waitForAbsent(' 1 subagent');
      terminal.key('C-x');
      await terminal.waitFor('attempted 1, errors 0, unavailable');
      await terminal.waitForAbsent(' 1 task');
      terminal.key('Escape');
      await terminal.waitForAbsent('╭─ Background tasks');
      await terminal.untilComposer();
      await terminal.waitFor('Noted the cancellation.', {timeout: 30_000});
      await terminal.waitForAbsent(' 1 subagent');
      await exitWith(terminal);
    },
  },
  {
    name: 'chatgpt_plan_opens_at_connect',
    area: 'providers',
    title: 'ChatGPT plan has its own sign-in entry in the native provider panel',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const terminal = await tui.launch([], {waitForComposer: true, server: true});
      terminal.send('/connect');
      terminal.key('Enter');
      terminal.send('OpenAI ChatGPT');
      await terminal.waitFor(/OpenAI ChatGPT\s+Sign in/);
      terminal.key('Enter');
      await terminal.waitFor('Continue with ChatGPT');
      await terminal.waitFor('Dim stores your ChatGPT connection on this computer.');
      terminal.key('Escape');
      await terminal.waitFor(/OpenAI ChatGPT\s+Sign in/);
      terminal.key('Escape');
      await terminal.waitFor('302.AI');
      terminal.send('OpenAI Codex');
      const codexSearch = await terminal.waitFor('> OpenAI Codex');
      assert.equal(codexSearch.match(/OpenAI Codex/g)?.length, 1, 'Only the search input names Codex');
      terminal.key('Escape');
      await terminal.waitFor('302.AI');
      terminal.key('Escape');
      await terminal.waitForAbsent('Enter open');
      terminal.key('Escape');
      terminal.key('Escape');
      await terminal.untilComposer();
      await exitWith(terminal);
    },
  },
  {
    name: 'provider_panel_adds_and_keeps_a_custom_provider',
    area: 'providers',
    title: 'The provider panel adds a custom provider against the fixture on the production App Server and keeps it after a restart',
    async run(tui) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const open = () => tui.launch([], {waitForComposer: true, server: true});
      const terminal = await open();

      terminal.send('/connect');
      terminal.key('Enter');
      terminal.send('Add custom');
      await terminal.waitFor('Add custom provider');
      terminal.key('Enter');
      await terminal.waitFor('Name:');
      terminal.send('Fixture provider');
      terminal.key('Enter');
      terminal.send(tui.model.url);
      terminal.key('Enter');
      terminal.send('fixture-key');
      terminal.key('Enter');
      // The prefix and Test + apply take an empty answer each.
      terminal.key('Enter');
      terminal.key('Enter');
      await terminal.waitFor('Disable provider', {timeout: 40_000});
      assert(terminal.capture().includes('Added Fixture provider'), 'the create was applied');
      terminal.key('Escape');
      await terminal.waitFor('Enter open', {describe: 'the providers list again'});
      await terminal.waitForAbsent('Disable provider');
      terminal.key('Escape');
      await terminal.waitFor('302.AI', {describe: 'the cleared provider filter'});
      terminal.key('Escape');
      await terminal.waitForAbsent('Providers');
      terminal.key('Escape');
      terminal.key('Escape');
      await terminal.untilComposer();

      await terminal.sendPrompt('a turn through the added provider');
      await terminal.waitFor(ANSWER);
      const turn = await waitForRequest(
        tui.model,
        (request) =>
          (request.tools ?? []).length > 0 && userText(request).includes('a turn through the added provider'),
        {describe: 'the turn through the added provider'},
      );
      assert.equal(turn.authorization, 'Bearer fixture-key', 'the turn used the added provider');
      await exitWith(terminal);

      tui.stopDaemon();
      const restarted = await open();
      restarted.send('/connect');
      restarted.key('Enter');
      restarted.send('Fixture');
      await restarted.waitFor('Fixture provider');
      await restarted.waitFor('ready');
      restarted.key('Escape');
      restarted.key('Escape');
      await restarted.waitForAbsent('Providers');
      restarted.key('Escape');
      restarted.key('Escape');
      await restarted.untilComposer();
      await exitWith(restarted);
    },
  },
  {
    name: 'prompt_suggestion_offers_and_takes_the_next_message',
    area: 'suggestions',
    title: 'A completed turn offers the next message; Tab takes it in scrollback, Tab keeps the focus in fullscreen, Right takes it there, and Escape withdraws it',
    async run(tui) {
      const OFFER = /run the fixture suite #(\d+)/;
      const prediction = (request) => userText(request).startsWith('You predict the next message');
      let next = 0;
      await tui.setup({
        respond: (request) =>
          prediction(request) ? {text: `run the fixture suite #${(next += 1)}`} : {text: ANSWER},
        documents: {'rust/prompt-suggestion.json': {enabled: true, maxChars: 80}},
      });
      const predictions = () => tui.model.requests.filter((entry) => prediction(entry.body)).length;
      const drawn = (terminal) => OFFER.exec(terminal.capture())?.[0];
      const takeTurn = async (terminal, text) => {
        await terminal.sendPrompt(text);
        await terminal.waitFor(ANSWER);
        const deadline = Date.now() + 30_000;
        for (;;) {
          const offer = drawn(terminal);
          if (offer) return offer;
          if (Date.now() >= deadline) {
            throw new Error(`waited 30000ms for a suggestion offer\n${terminal.capture()}`);
          }
          await sleep(100);
        }
      };
      const clears = async (terminal, offer) => {
        terminal.key('C-c');
        await terminal.waitFor('Press Ctrl+C again to exit', {describe: 'the cleared draft'});
        assert(!terminal.capture().includes(offer), 'the cleared draft leaves no offer behind');
      };

      for (const args of [[], ['--fullscreen']]) {
        const scrollback = args.length === 0;
        const terminal = await tui.launch(args, {waitForComposer: true});

        const first = await takeTurn(terminal, 'offer me the next message');
        terminal.key('Tab');
        if (scrollback) {
          terminal.send('x');
          await terminal.waitFor(`${first}x`, {describe: 'the offer Tab completed into the draft'});
        } else {
          await terminal.waitFor(first, {describe: 'the offer Tab left alone'});
          terminal.key('Enter');
          const sent = await settleWithout(
            tui.model,
            (request) => userText(request) === first,
            {describe: 'the offer Tab and Enter did not send'},
          );
          assert(sent, 'fullscreen Tab kept the focus and Enter did not send the offer');
          terminal.key('Right');
          terminal.send('z');
          await terminal.waitFor(`${first}z`, {describe: 'the offer Right put in the draft'});
        }
        await clears(terminal, first);

        const second = await takeTurn(terminal, 'offer it again');
        assert.notEqual(second, first, 'the next completed turn draws a different offer');
        terminal.key('Right');
        assert(
          !tui.model.requests.some((entry) => userText(entry.body) === second),
          'taking the offer fills the draft without sending it',
        );
        terminal.send('z');
        await terminal.waitFor(`${second}z`, {describe: 'the offer Right put in the draft'});
        await clears(terminal, second);

        const third = await takeTurn(terminal, 'offer it one more time');
        assert.notEqual(third, second, 'each completed turn draws its own offer');
        const asked = predictions();
        terminal.key('Escape');
        await terminal.waitForAbsent(third);
        assert.equal(predictions() - asked, 0, 'Escape withdraws the offer without asking again');
        await exitWith(terminal);
      }
    },
  },
  {
    name: 'suggestion_asks_nothing_while_a_draft_exists',
    area: 'suggestions',
    title: 'A draft withdraws the offer and asks for no other suggestion until the next turn completes',
    async run(tui) {
      const prediction = (request) => userText(request).startsWith('You predict the next message');
      let next = 0;
      await tui.setup({
        respond: (request) => (prediction(request) ? {text: `draft offer #${(next += 1)}`} : {text: ANSWER}),
        documents: {'rust/prompt-suggestion.json': {enabled: true, maxChars: 80}},
      });
      const predictions = () => tui.model.requests.filter((entry) => prediction(entry.body)).length;
      const terminal = await tui.launch([], {waitForComposer: true});

      await terminal.sendPrompt('offer me something');
      await terminal.waitFor(ANSWER);
      await terminal.waitFor('draft offer #1', {timeout: 30_000});
      assert.equal(predictions(), 1, 'the completed turn asked once');

      terminal.send('a draft of my own');
      await terminal.waitFor('a draft of my own');
      await terminal.waitForAbsent('draft offer #1');
      assert(
        await settleWithout(tui.model, (request) => prediction(request), {after: predictions()}),
        'the draft asked for no other suggestion',
      );
      assert.equal(predictions(), 1, 'still one suggestion request while the draft exists');

      terminal.key('Enter');
      await terminal.waitFor(ANSWER);
      await terminal.waitFor('draft offer #2', {timeout: 30_000});
      assert.equal(predictions(), 2, 'the next completed turn asked again');
      await exitWith(terminal);
    },
  },
  {
    name: 'daemon_build_mismatch_notice_scrollback',
    area: 'daemon',
    title: 'Scrollback says the kept daemon is another build of this version, on Home and on a direct resume, names the command that stops it, stays silent for a matching build, and calls an unmarked daemon unverified',
    async run(tui) {
      const matched = await otherBuildNotice(tui);
      await exitWith(matched);
      await unverifiedBuildNotice(tui);
    },
  },
  {
    name: 'daemon_build_mismatch_notice_fullscreen',
    area: 'daemon',
    title: 'Fullscreen shows the same other-build notice on Home and on a direct resume, and an explicit --server never gets it',
    async run(tui) {
      const matched = await otherBuildNotice(tui, {fullscreen: true});
      await exitWith(matched);
      // The managed server is a separate artifact with a product profile of its
      // own, so the fixture daemon leaves first.
      tui.stopDaemon();
      const served = await tui.launch([], {
        waitForComposer: true,
        server: true,
        env: {DIM_TEST_BUILD_ID: 'build-2026-11-18'},
      });
      const screen = served.capture({history: true});
      assert(
        !screen.includes(OTHER_BUILD_NOTICE) && !screen.includes('could not be verified'),
        `an explicit --server gets no embedded-build notice: ${screen}`,
      );
      await exitWith(served);
    },
  },
  {
    name: 'daemon_stop_reports_disconnect_and_resume_replays_history',
    area: 'daemon',
    title: 'A stopped daemon tries to reconnect while keeping the draft, then names the resume command and replays history on resume',
    async run(tui) {
      const RESUMED_ANSWER = 'The resumed session answered the new prompt, not a replay.';
      await tui.setup({
        respond: (request) =>
          (request.tools ?? []).length > 0 && userText(request).includes('after restart')
            ? {text: RESUMED_ANSWER}
            : {text: ANSWER},
      });
      const terminal = await tui.launch([], {
        waitForComposer: true,
        env: {DIM_TEST_RECONNECT_TIMEOUT_MS: '500'},
      });

      await terminal.sendPrompt('remember this');
      await terminal.waitFor(ANSWER);
      terminal.send('unfinished follow-up');
      await terminal.waitFor('unfinished follow-up');

      tui.stopDaemon();
      await terminal.waitFor('Reconnecting to App Server…');
      await terminal.waitFor('Disconnected; draft kept');
      assert(
        terminal.capture().includes('unfinished follow-up'),
        'the disconnected interface still shows the draft it kept',
      );
      const screen = await terminal.waitFor('dimcode --resume');
      const resume = /dimcode --resume ([0-9a-f-]{36})/.exec(screen);
      assert(resume, `the notice names the resume command: ${screen}`);
      terminal.key('C-c');
      assert.equal((await terminal.waitForExit()).status, 0);
      assert(restoreTail(terminal.raw()).includes('\u001b[?25h'), 'the terminal is restored when the daemon leaves');

      const resumed = await tui.launch(['--resume', resume[1]], {waitForComposer: true});
      await resumed.waitFor('remember this', {history: true});
      await resumed.waitFor(ANSWER, {history: true});
      await resumed.sendPrompt('after restart');
      // The replayed answer is already on screen, so the new turn is proven by
      // an answer only the new prompt can produce.
      await resumed.waitFor(RESUMED_ANSWER, {describe: 'the answer to the new prompt'});
      assert.equal(lastTurnText(tui.model), 'after restart', 'the resumed session sent the new prompt, not a replay');

      await exitWith(resumed);
    },
  },
  {
    name: 'daemon_drained_handover_recovers_two_windows_in_place',
    area: 'daemon',
    title: 'Staged update drains active work and automatically restores two windows and their draft before a second, immediate shutdown',
    async run(tui) {
      const DRAINED_ANSWER = 'The drained turn finished before handover.';
      const AFTER_HANDOVER = 'The preserved draft ran on the replacement daemon.';
      const AFTER_INTERRUPT = 'Conversation continued cleanly after drain timeout.';
      let releaseDrained;
      const drainedGate = new Promise((resolve) => {
        releaseDrained = resolve;
      });
      let releaseBlocked;
      const blockedGate = new Promise((resolve) => {
        releaseBlocked = resolve;
      });
      await tui.setup({
        respond: async (request) => {
          if ((request.tools ?? []).length === 0) return {text: ANSWER};
          const text = userText(request);
          if (text.includes('slow drained turn')) {
            await drainedGate;
            return {text: DRAINED_ANSWER};
          }
          if (text.includes('follow-up from window B')) {
            return {text: AFTER_HANDOVER};
          }
          if (text.includes('blocked turn')) {
            await blockedGate;
            return {text: 'never reached'};
          }
          if (text.includes('after interruption')) {
            return {text: AFTER_INTERRUPT};
          }
          return {text: ANSWER};
        },
      });
      const prepareUpdate = installUpdateFixture(tui);
      const socket = path.join(tui.home, 'rust', 'daemon.sock');
      const windowA = await tui.launch([], {cols: 120, rows: 30, waitForComposer: true});
      await windowA.sendPrompt('before handover');
      await windowA.waitFor(ANSWER);

      const inspect = await rpc(socket);
      const listed = await inspect.call('session.summaries', {});
      assert(!listed.error, `session.summaries failed: ${JSON.stringify(listed.error)}`);
      const sessionId = listed.result[0]?.sessionId;
      assert(sessionId, 'expected an active session id');

      const windowB = await tui.launch(['--resume', sessionId], {cols: 120, rows: 30, waitForComposer: true});
      await windowB.waitFor('before handover', {history: true});
      await windowB.waitFor(ANSWER, {history: true});
      windowB.send('follow-up from window B');
      await windowB.waitFor('follow-up from window B');

      const beforeDrained = tui.model.requests.length;
      windowA.send('slow drained turn');
      windowA.key('Enter');
      await waitForRequest(tui.model, (body) => userText(body).includes('slow drained turn'), {
        after: beforeDrained,
        describe: 'the active turn before drain',
      });

      const {live, next, ready} = prepareUpdate(inspect.hello.serverVersion);
      const update = tui.runCommandAsync(['--home', tui.home, '--model-config', tui.modelFile, 'update'], {
        env: {DIMCODE_NPM_PACKAGE: 'dimcode-alpha', PATH: '/usr/bin:/bin'},
      });
      try {
        await Promise.race([
          update.then(() => assert.fail('update finished before the active turn')),
          waitUntil(async () => {
            const reply = await inspect.call('session.attach', {sessionId: 'drain-probe'});
            return reply.error?.data?.appError === 'daemon_draining';
          }, {describe: 'update to reject new attaches during drain'}),
        ]);
        assert.equal(JSON.parse(fs.readFileSync(live)).version, inspect.hello.serverVersion);
        releaseDrained();
        await windowA.waitFor('Reconnecting to App Server…');
        await windowB.waitFor('Reconnecting to App Server…');
        assert(windowA.alive(), 'window A stays open while reconnecting');
        assert(windowB.alive(), 'window B stays open while reconnecting');
        assert(
          windowB.capture().includes('follow-up from window B'),
          'window B keeps its composer draft while reconnecting',
        );
      } finally {
        inspect.stream.destroy();
        releaseDrained();
        fs.writeFileSync(ready, '');
        await update;
      }
      assert.equal(JSON.parse(fs.readFileSync(live)).version, next);
      await windowA.waitFor('Reconnected to App Server.');
      await windowB.waitFor('Reconnected to App Server.');
      await windowA.waitFor(DRAINED_ANSWER, {history: true});
      await windowB.waitFor(DRAINED_ANSWER, {history: true});

      windowB.key('Enter');
      await windowB.waitFor(AFTER_HANDOVER);
      await windowA.waitFor(AFTER_HANDOVER);

      const replacement = await rpc(socket);
      assert(replacement.hello.instanceId && replacement.hello.instanceId !== inspect.hello.instanceId);
      const history = await replacement.call('session.history', {sessionId, branchId: 'main'});
      replacement.stream.destroy();
      assert(!history.error, `session.history failed: ${JSON.stringify(history.error)}`);
      const prompts = history.result.events.filter((event) => event.type === 'input' && event.data.user);
      assert.deepEqual(prompts.map((event) => event.data.user.content[0].text), [
        'before handover', 'slow drained turn', 'follow-up from window B',
      ]);

      const beforeBlocked = tui.model.requests.length;
      windowA.send('blocked turn');
      windowA.key('Enter');
      await waitForRequest(tui.model, (body) => userText(body).includes('blocked turn'), {
        after: beforeBlocked,
        describe: 'the blocked turn before immediate handover',
      });

      const cutClient = await rpc(socket);
      const cutReply = await cutClient.call('daemon.shutdown', {drain: true, drainTimeoutMs: 0});
      cutClient.stream.destroy();
      assert(!cutReply.error, `immediate drained shutdown failed: ${JSON.stringify(cutReply.error)}`);
      releaseBlocked();

      await windowA.waitFor('Reconnecting to App Server…');
      await windowB.waitFor('Reconnecting to App Server…');
      await tui.runCommandAsync(['--home', tui.home, '--model-config', tui.modelFile, 'daemon', 'start']);
      await windowA.waitFor('Reconnected to App Server; previous turn interrupted.');
      await windowB.waitFor('Reconnected to App Server; previous turn interrupted.');

      await windowA.sendPrompt('after interruption');
      await windowA.waitFor(AFTER_INTERRUPT);
      await windowB.waitFor(AFTER_INTERRUPT);

      await exitWith(windowB);
      await exitWith(windowA);
    },
  },
  {
    name: 'npm_launcher_streams_and_passes_interrupts',
    area: 'launcher',
    title: 'The npm launcher runs the native TUI and forwards terminal input and exit status',
    async run(tui, {repository} = {}) {
      await tui.setup({respond: () => ({text: ANSWER})});
      const wrapper = path.join(tui.root, 'wrapper');
      const platform = `${process.platform}-${process.arch}`;
      const packageDir = path.join(wrapper, 'node_modules', `dimcode-${platform}`, 'bin');
      fs.mkdirSync(packageDir, {recursive: true});
      fs.writeFileSync(
        path.join(wrapper, 'node_modules', `dimcode-${platform}`, 'package.json'),
        JSON.stringify({name: `dimcode-${platform}`}),
      );
      // The case's home lives on the system temporary directory, which need not
      // share a filesystem with the checkout or `--binary`, so the platform
      // package gets a copy that keeps the executable mode.
      const packaged = path.join(packageDir, 'dimcode');
      fs.copyFileSync(tui.binary, packaged);
      fs.chmodSync(packaged, 0o755);
      const launcherDir = path.join(wrapper, 'bin');
      fs.mkdirSync(launcherDir, {recursive: true});
      fs.copyFileSync(path.join(repository, 'npm', 'bin', 'dimcode.mjs'), path.join(launcherDir, 'dimcode.mjs'));
      fs.copyFileSync(path.join(repository, 'npm', 'package.json'), path.join(wrapper, 'package.json'));

      const terminal = await tui.launch(['--home', tui.home, '--model-config', tui.modelFile], {
        command: ['node', path.join(launcherDir, 'dimcode.mjs')],
        waitForComposer: true,
      });

      await terminal.sendPrompt('launcher prompt');
      await terminal.waitFor(ANSWER);
      assert.equal(lastTurnText(tui.model), 'launcher prompt');

      // The pre-interrupt barrier is the product's own settled status; the
      // status row alone may not have been drawn yet.
      await terminal.waitForRaw((raw) => /state=(done|idle|error)/.test(afterLastWorking(raw)), {
        describe: 'the settled run before the interrupt',
      });
      terminal.key('C-c');
      await terminal.waitFor(/Press Ctrl\+C again to exit|Interrupt requested; Ctrl\+C again to exit/, {
        describe: 'the interrupt confirmation',
      });
      assert(terminal.alive(), 'the first interrupt keeps the interface');
      terminal.key('C-c');
      const status = await terminal.waitForExit();
      assert.equal(status.status, 130, 'a second interrupt ends the CLI with the interrupt status');
      assert(restoreTail(terminal.raw()).includes('\u001b[?25h'), 'the launcher leaves the terminal restored');
    },
  },
];

export {scenarios};
