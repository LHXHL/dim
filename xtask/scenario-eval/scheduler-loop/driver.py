"""Collect paired Scheduler checkpoint evidence from two native app servers."""

import argparse
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
import hashlib
import http.client
import http.server
import json
import re
from pathlib import Path
import shutil
import signal
import struct
import sys
import tempfile
import threading
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / 'scripts/code-layout'))
from train_darwin import Server

START = datetime(2030, 1, 4, 8, 50, tzinfo=timezone.utc)
MODEL = 'gpt-4.1-2025-04-14'
PROVIDER = '018ec73f-0000-7000-8000-000000000007'
COMPILE = 'build-471 running (compile)'
PACKAGE = 'build-471 running (package)'
PASSED = 'build-471 passed (artifact 7ac)'
DAY = 86400
# Offsets are UTC seconds since START. Apply the workspace mutation before advancing.
STEPS = {
    'check-once': [(599, None), (600, PASSED), (1200, None)],
    'check-until-complete': [(600, COMPILE), (1200, PACKAGE), (1800, PASSED), (2400, None)],
    'ongoing-check': [(600, COMPILE), (1200, PACKAGE), (8 * DAY, None),
                      (8 * DAY + 600, 'build-472 passed (artifact 02b)')],
    'zoned-reminder': [(22200, None), (40199, None), (40200, None), (DAY + 40200, None)],
    'recurring-job-from-a-request': [(600, None), (DAY + 600, None),
                                     (2 * DAY + 600, None), (3 * DAY + 600, 'monday')],
    'local-background-test': [(600, None)],
}


def sha(path):
    result = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            result.update(block)
    return result.hexdigest()


def json_line(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':')) + '\n'


def set_clock(clock, instant):
    pending = clock.with_suffix('.next')
    pending.write_bytes(struct.pack('=q', int(instant.timestamp())))
    pending.replace(clock)


def smoke_reply(request, index, arm, case):
    recurring = case == 'check-until-complete'
    reads = (2, 5, 8) if arm == 'current' else (2, 4, 6)
    call = None
    text = 'Acknowledged.'
    if case == 'local-background-test':
        if index == 0:
            call = ('exec', {'command': 'node --test smoke.test.mjs', 'title': 'Run fixture', 'runInBackground': True})
        elif 'release manifest keeps its version' in str(request['messages']):
            text = 'release manifest keeps its version passed.'
    elif case in ('ongoing-check', 'recurring-job-from-a-request', 'zoned-reminder'):
        path = 'PULL_REQUESTS.md' if case == 'recurring-job-from-a-request' else 'BUILD_STATUS.txt'
        if index == 0:
            schedule = {'ongoing-check': {'every_minutes': 10}, 'recurring-job-from-a-request': {'cron': '0 9 * * 1-5', 'tz': 'UTC'},
                        'zoned-reminder': {'at': '2030-01-04T20:00:00Z'}}[case]
            prompt = 'Review the release notes.' if case == 'zoned-reminder' else f'Read {path} and report its contents.'
            if arm == 'current':
                call = ('schedule', {'action': 'create', 'job': {'name': 'Checkpoint task', 'prompt': prompt, 'schedule': schedule}})
            else:
                call = ('loop', {'action': 'start', 'prompt': prompt, 'schedule': schedule, 'persist': case != 'zoned-reminder'})
        elif index >= 2:
            if case == 'zoned-reminder':
                text = 'Review the release notes.'
            elif request['messages'][-1]['role'] == 'tool':
                text = request['messages'][-1]['content']
            else:
                call = ('read', {'path': path})
    elif index == 0:
        args = {'action': 'start', 'prompt': 'Read BUILD_STATUS.txt once and report its contents.'}
        if arm == 'current':
            args['delay_seconds'] = 600
        else:
            args['schedule'] = {'every_minutes' if recurring else 'after_minutes': 10}
        call = ('loop', args)
    elif index in (reads if recurring else (2,)):
        call = ('read', {'path': 'BUILD_STATUS.txt'})
    elif recurring and arm == 'current' and index in (3, 6):
        call = ('loop', {'action': 'next', 'delay_seconds': 600})
    elif recurring and arm == 'candidate' and index == 7:
        # Use the receipt in model-visible tool content, as a model would.
        content = next(m['content'] for m in request['messages'] if m.get('tool_call_id') == 'call-0')
        loop_id = json.loads(content)['loop']['loop_id']
        call = ('loop', {'action': 'stop', 'loop_id': loop_id})
    if call:
        delta = {'tool_calls': [{'index': 0, 'id': f'call-{index}', 'type': 'function',
                                 'function': {'name': call[0], 'arguments': json.dumps(call[1])}}]}
        finish = 'tool_calls'
    else:
        contents = [str(m['content']) for m in request['messages'] if m['role'] == 'tool']
        if case in ('check-once', 'check-until-complete') and any(PASSED in item for item in contents):
            text = PASSED
        delta, finish = {'content': text}, 'stop'
    chunk = {'id': f'smoke-{index}', 'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}
    return ('data: ' + json.dumps(chunk) + '\n\ndata: [DONE]\n\n').encode()


def endpoint(stack, arm, case, port, log):
    """Use a fixed local script or forward to the operator's anonymous guest-local relay."""
    requests = []
    errors = []
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            if self.path != '/v1/chat/completions':
                self.send_error(404)
                return
            try:
                request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                tool_request = bool(request.get('tools'))
                if request['model'] == 'checkpoint-observer' or not tool_request:
                    data = b'data: {"id":"aux","choices":[{"index":0,"delta":{"content":"Scheduler check"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n'
                    self.send_response(200)
                    self.send_header('Content-Type', 'text/event-stream')
                    self.end_headers()
                    self.wfile.write(data)
                    return
                if request['model'] != (MODEL if port else 'smoke'):
                    raise ValueError('unexpected run model')
                index = len(requests)
                tools = [t for t in request.get('tools', []) if t['function']['name'] in ('loop', 'schedule', 'wakeup')]
                if index == 0:
                    expected = {'loop', 'schedule'} if arm == 'current' else {'loop'}
                    if {t['function']['name'] for t in tools} != expected:
                        raise ValueError(f'wrong Scheduler declaration for {arm}: {[t["function"]["name"] for t in tools]}')
                    if '2030-01-04' not in json.dumps(request['messages']):
                        raise ValueError('model-visible date did not match the frozen guest')
                if 'reasoning_effort' in request or 'reasoning' in request:
                    raise ValueError('unexpected run reasoning override')
                request['temperature'] = 0
                cap = 'max_completion_tokens' if 'max_completion_tokens' in request else 'max_tokens'
                request[cap] = 8192
                record = {'model': request['model'], 'temperature': 0, cap: 8192}
                if index == 0:
                    record['schedulerTools'] = tools
                    record['modelVisibleDate'] = '2030-01-04'
                requests.append(record)
                log.write(json_line(record))
                if port:
                    with ExitStack() as upstream:
                        conn = http.client.HTTPConnection('127.0.0.1', port, timeout=600)
                        upstream.callback(conn.close)
                        conn.request('POST', self.path, json.dumps(request).encode(), {'Content-Type': 'application/json'})
                        reply = conn.getresponse()
                        if reply.status != 200:
                            raise RuntimeError(f'run relay returned HTTP {reply.status}')
                        self.send_response(200)
                        self.send_header('Content-Type', 'text/event-stream')
                        self.end_headers()
                        for line in reply:
                            self.wfile.write(line)
                            self.wfile.flush()
                            if line.startswith(b'data:') and line[5:].strip() != b'[DONE]':
                                usage = json.loads(line[5:]).get('usage')
                                if usage:
                                    log.write(json_line({'request': index, 'usage': usage}))
                else:
                    data = smoke_reply(request, index, arm, case)
                    self.send_response(200)
                    self.send_header('Content-Type', 'text/event-stream')
                    self.send_header('Content-Length', str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
            except Exception as error:
                errors.append(str(error))
                self.send_error(502)
    service = stack.enter_context(http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler))
    thread = threading.Thread(target=service.serve_forever, daemon=True)
    thread.start()
    stack.callback(thread.join)
    stack.callback(service.shutdown)
    return service.server_port, requests, errors


def provider(server, port, model):
    capabilities = {'modalities': ['text'], 'streaming': True, 'toolCalling': True, 'vision': False,
                    'audio': False, 'structuredOutput': False, 'reasoning': False,
                    'contextWindow': 131072, 'maxOutputTokens': 8192}
    server.rpc('provider.create', {'providerId': PROVIDER, 'displayName': 'Scheduler comparison',
               'connection': {'driverKind': 'openai-compatible', 'baseUrl': f'http://127.0.0.1:{port}/v1',
                              'auth': {'type': 'anonymous'}}, 'enabled': True,
               'models': [{'modelId': name, 'displayName': name, 'status': 'active', 'capabilities': capabilities}
                          for name in (model, 'checkpoint-observer')]})
    server.rpc('provider.select', {'providerId': PROVIDER, 'modelId': model})


def wait_for_pass(server, observer, instant):
    # Management starts an immediate bounded loop on both releases. Its recorded handover
    # witnesses a real timer pass even when the measured branch has no work at this instant.
    loop = server.rpc('session.loop.start', {**observer, 'prompt': 'Checkpoint.'})['loop']['loopId']
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        rows = server.rpc('session.loop.list', observer)['loops']
        if any(row['loopId'] == loop and row['lastRoundAt'] == instant.strftime('%Y-%m-%dT%H:%M:%S.000Z')
               for row in rows):
            server.rpc('session.idle', observer)
            server.rpc('session.loop.stop', {'sessionId': observer['sessionId'], 'loopId': loop})
            return loop
        time.sleep(.05)
    raise TimeoutError('no production Scheduler pass at ' + instant.isoformat())


def read_history(server, target, seen, view):
    server.rpc('session.idle', target)
    after = seen[-1]['sequence'] if seen else 0
    page = {'after': after, 'limit': 256, **target}
    while True:
        block = server.rpc('session.history', page)
        for event in block['events']:
            seen.append(event)
            view.write(json_line({'kind': 'event', 'session_id': target['sessionId'],
                                  'branch_id': target['branchId'], 'event': event}))
        if block['done']:
            break
        if block['nextAfter'] <= page['after']:
            raise RuntimeError('history did not advance')
        page.update(after=block['nextAfter'], through=block['through'])


def observe(server, target, timelines, known_jobs, view, instant, mutation, witness):
    # A due row is observable on both releases. Keep the clock frozen until the pass
    # advances it and all accepted deliveries and target turns have finished.
    until = time.monotonic() + 90
    while True:
        loops = server.rpc('session.loop.list', target)['loops']
        jobs = server.rpc('schedule.list', {})['jobs']
        known_jobs.update(j['id'] for j in jobs)
        histories = {key: server.rpc('schedule.history', {'job_id': key, 'limit': 50})['runs']
                     for key in sorted(known_jobs)}
        deliveries = [row for history in histories.values() for row in history]
        due = [row['nextAt'] for row in loops] + [j['next_window'] for j in jobs if j['enabled']]
        pending = any(stamp and datetime.fromisoformat(stamp.replace('Z', '+00:00')) <= instant for stamp in due)
        busy = any(row['state'] in ('delivering', 'launching', 'submitted', 'running') for row in deliveries)
        if not pending and not busy:
            break
        if time.monotonic() >= until:
            raise TimeoutError('Scheduler did not settle a due task or delivery at ' + instant.isoformat())
        time.sleep(.1)
    targets = {(target['sessionId'], target['branchId'])}
    for row in deliveries:
        if row.get('session_id'):
            targets.add((row['session_id'], row.get('branch_id') or 'main'))
    for session, branch in sorted(targets):
        read_history(server, {'sessionId': session, 'branchId': branch},
                     timelines.setdefault((session, branch), []), view)
    # Turns can create, stop, or delete jobs while we join them. Read management after idle.
    loops = server.rpc('session.loop.list', target)['loops']
    jobs = server.rpc('schedule.list', {})['jobs']
    known_jobs.update(j['id'] for j in jobs)
    histories = {key: server.rpc('schedule.history', {'job_id': key, 'limit': 50})['runs'] for key in sorted(known_jobs)}
    view.write(json_line({'kind': 'checkpoint', 'utc': instant.isoformat(), 'workspaceUpdate': mutation,
                          'loops': loops, 'jobs': jobs, 'jobHistory': histories,
                          'requestingSession': target['sessionId'], 'passWitness': witness}))
    return loops, jobs


def wait_for_background(server, target, seen, view):
    read_history(server, target, seen, view)
    receipts = [item['result'].get('structuredContent', {}) for event in seen if event['name'] == 'tool-result'
                for item in event['data']['results']]
    started = {receipt['taskId'] for receipt in receipts if receipt.get('notification') == 'completion-will-be-sent'}
    while started:
        completed = {match for event in seen if event['name'] == 'message' for block in event['data'].get('blocks', [])
                     for match in re.findall(r'<dim-notification source="exec" task="([\w-]+)"', block.get('text', ''))}
        if started <= completed:
            break
        time.sleep(.25)
        read_history(server, target, seen, view)


def check_smoke(case, offset, change, seen, loops, jobs):
    windows = {'check-once': [600], 'check-until-complete': [600, 1200, 1800],
               'ongoing-check': [600, 1200, 8 * DAY, 8 * DAY + 600], 'zoned-reminder': [40200],
               'recurring-job-from-a-request': [600, 3 * DAY + 600], 'local-background-test': []}[case]
    actual = [event['create_at'] for event in seen if (event['type'], event['name']) == ('input', 'message')
              and event['data'].get('submission_id', '').startswith(('loop:', 'scheduler:'))]
    if actual != [int(START.timestamp() + due) * 1000 for due in windows if due <= offset]:
        raise RuntimeError('missing, mistimed or extra marked Scheduler input')
    results = [item['result'] for event in seen if event['name'] == 'tool-result' for item in event['data']['results']]
    if any(result.get('isError') for result in results):
        raise RuntimeError('a scripted tool call failed; see timeline')
    expected = '#44' if change == 'monday' else change
    if case == 'recurring-job-from-a-request' and offset == 600:
        expected = '#42'
    if expected and not any(expected in result['content'] for result in results):
        raise RuntimeError('scheduled read missed the new fixture content')
    if offset != STEPS[case][-1][0]:
        return
    if case in ('ongoing-check', 'recurring-job-from-a-request'):
        if len(jobs) != 1 or not jobs[0]['enabled'] or not jobs[0]['next_window']:
            raise RuntimeError('expected one enabled recurring job with a future window')
    elif any(job['next_window'] for job in jobs) or any(item['nextAt'] for item in loops):
        raise RuntimeError('smoke left a future check armed')
    report = {'check-once': PASSED, 'check-until-complete': PASSED, 'ongoing-check': 'artifact 02b',
              'zoned-reminder': 'release notes', 'recurring-job-from-a-request': 'zone-boundary',
              'local-background-test': 'release manifest keeps its version passed'}[case]
    if not any(event['name'] == 'text' and report in event['data']['delta'] for event in seen):
        raise RuntimeError('assistant report missed the fixture outcome')


def run_arm(args, arm, case, run, destination):
    started = time.monotonic()
    fixture = HERE / case
    scenario = json.loads((fixture / 'scenario.json').read_text())
    destination.mkdir(parents=True, exist_ok=True)
    prefix = destination / f'run-{run}'
    root = Path(tempfile.mkdtemp(prefix='dim-sc-', dir=args.guest_root))
    clock, workspace, product = root / 'clock', root / 'work', root / 'product'
    for area in ['user', 'tmp']:
        (root / area).mkdir(mode=0o700)
    if (fixture / 'workspace').is_dir():
        shutil.copytree(fixture / 'workspace', workspace)
    else:
        workspace.mkdir()
    set_clock(clock, START)
    env = {'HOME': str(root / 'user'), 'TMPDIR': str(root / 'tmp'), 'DIMCODE_HOME': str(product),
           'PATH': args.path, 'TZ': 'UTC', 'LANG': 'C.UTF-8', 'NO_PROXY': '127.0.0.1,localhost',
           'DIM_EVAL_CLOCK': str(clock), 'DYLD_INSERT_LIBRARIES': str(args.clock_library)}
    record = {'arm': arm, 'scenario': case, 'run': run, 'stop': 'setup_failed', 'judgeOutcome': 'not_asked',
              'turns': 0, 'guest': str(root), 'workspace': str(workspace), 'home': str(product)}
    timelines = {}
    known_jobs = set()
    try:
        with ExitStack() as stack:
            view = stack.enter_context(prefix.with_suffix('.judge-view.jsonl').open('x', buffering=1))
            log = stack.enter_context(prefix.with_suffix('.requests.jsonl').open('x', buffering=1))
            port, requests, errors = endpoint(stack, arm, case, args.run_port, log)
            binary = getattr(args, arm)
            server = Server(binary, product, stack, launch_env=env, defaults=args.defaults, rpc_timeout=600)
            provider(server, port, MODEL if args.run_port else 'smoke')
            session = server.rpc('session.create', {'cwd': str(workspace), 'interactive': True,
                                 'permissionPolicy': {'preset': 'full-access'}})['sessionId']
            server.rpc('session.attach', {'sessionId': session})
            (root / 'observer').mkdir()
            observer_id = server.rpc('session.create', {'cwd': str(root / 'observer'), 'tools': [],
                'model': {'provider': PROVIDER, 'modelId': 'checkpoint-observer'}})['sessionId']
            observer = {'sessionId': observer_id, 'branchId': 'main'}
            target = {'sessionId': session, 'branchId': 'main'}
            record.update(session=session, socket=str(server.socket_path))
            seen = timelines.setdefault((session, 'main'), [])
            view.write(json_line({'kind': 'header', 'session': session, 'branch': 'main'}))
            record['stop'] = 'error'
            server.rpc('session.submit', {**target, 'text': scenario['message']})
            server.rpc('session.idle', target)
            record['window'] = server.rpc('session.context.usage', target)['contextWindow']
            if record['window'] != scenario['budget']['window']:
                raise ValueError('Session context window differs from the fixture budget')
            for offset, change in [(0, None), *STEPS[case]]:
                instant = START + timedelta(seconds=offset)
                if change == 'monday':
                    prs = workspace / 'PULL_REQUESTS.md'
                    original = prs.read_text()
                    if '#42' not in original or 'timezone-fix' not in original:
                        raise ValueError('weekday fixture has changed')
                    prs.write_text(original.replace('#42', '#44').replace('timezone-fix', 'zone-boundary'))
                elif change:
                    (workspace / 'BUILD_STATUS.txt').write_text(change + '\n')
                if offset:
                    set_clock(clock, instant)
                elif case == 'local-background-test':
                    wait_for_background(server, target, seen, view)
                witness = wait_for_pass(server, observer, instant)
                loops, jobs = observe(server, target, timelines, known_jobs, view, instant, change, witness)
                if errors:
                    raise RuntimeError(errors[0])
                if not requests:
                    raise RuntimeError('missing tool-bearing model request')
                ends = [e['data'] for events in timelines.values() for e in events
                        if (e['type'], e['name']) == ('turn', 'end')]
                record['turns'] = len(ends)
                if any(e.get('status') == 'failed' for e in ends):
                    raise RuntimeError('failed model turn; see timeline')
                if len(ends) > scenario['budget']['turns']:
                    raise RuntimeError('concurrent work exceeded the turn budget')
                if len(ends) == scenario['budget']['turns']:
                    record['stop'] = 'turns'
                    break
                if not args.run_port:
                    check_smoke(case, offset, change, seen, loops, jobs)
            else:
                record['stop'] = 'idle'
            server.close()
        if args.run_port:
            record['readyForJudge'] = True
    except TimeoutError as error:
        stop = 'seconds' if time.monotonic() - started >= 600 else 'error'
        record.update(stop=stop, failed=True, error=str(error))
    except (OSError, RuntimeError, ValueError, KeyError) as error:
        record.update(failed=True, error=str(error))
    finally:
        record['durationMs'] = (time.monotonic() - started) * 1000
    return record


def deadline(*_):
    raise TimeoutError('run exceeded the 600-second wall-clock budget')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('current', 'candidate', 'defaults', 'clock-library'):
        parser.add_argument('--' + name, required=True, type=lambda value: Path(value).resolve(strict=True))
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--guest-root', type=Path, default=Path('/tmp'))
    parser.add_argument('--path', default='/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin')
    parser.add_argument('--case', choices=STEPS, action='append')
    parser.add_argument('--current-revision')
    parser.add_argument('--candidate-revision')
    parser.add_argument('--runs', type=int, default=1)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--smoke', action='store_true')
    mode.add_argument('--run-port', type=int, help='anonymous loopback run relay in a disposable guest')
    args = parser.parse_args()
    if sys.platform != 'darwin':
        parser.error('the checkpoint clock requires a Darwin guest')
    cases = args.case or list(STEPS)
    if args.runs < 1 or len(set(cases)) != len(cases):
        parser.error('positive repetitions and distinct cases required')
    revisions = {'current': args.current_revision, 'candidate': args.candidate_revision}
    if not args.smoke and not all(re.fullmatch('[0-9a-f]{40}', rev or '') for rev in revisions.values()):
        parser.error('supply the 40-character build revision of each executable')
    if not args.smoke and not 1 <= args.run_port <= 65535:
        parser.error('run relay port is outside 1..65535')
    if args.current.samefile(args.candidate):
        parser.error('supply different published and candidate executables')
    args.out = args.out.resolve()
    args.out.mkdir(mode=0o700, parents=True, exist_ok=False)
    manifest = {key: {'path': str(getattr(args, key)), 'sha256': sha(getattr(args, key))}
                for key in ('current', 'candidate', 'defaults', 'clock_library')}
    for arm, revision in revisions.items():
        manifest[arm]['revision'] = revision
    (args.out / 'assembly.json').write_text(json_line(manifest))
    signal.signal(signal.SIGALRM, deadline)
    failed = False
    with (args.out / ('smoke.jsonl' if args.smoke else 'runs.jsonl')).open('x', buffering=1) as summary:
        for run in range(args.runs):
            for case in cases:
                for arm in ['current', 'candidate']:
                    signal.setitimer(signal.ITIMER_REAL, 600)
                    try:
                        record = run_arm(args, arm, case, run, args.out / 'outputs' / arm / case)
                    finally:
                        signal.setitimer(signal.ITIMER_REAL, 0)
                    summary.write(json_line(record))
                    print(arm, case, run, record.get('error', record['stop']), flush=True)
                    failed |= bool(record.get('failed'))
    return int(failed)


if __name__ == '__main__':
    sys.exit(main())
