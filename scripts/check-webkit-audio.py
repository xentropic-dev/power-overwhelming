#!/usr/bin/env python3
"""Exercise the real embedded helper, including native media controls.

Compile vendor/webkit/helper.c as presentation/build.rs does, then pass --helper.
Uses the current GTK display/audio sink; also works under xvfb-run. No pip deps.
The ignored Rust test supplies actual LocalPage folder/document HTTP routes.
"""

import argparse
import functools
import http.server
import json
import math
from pathlib import Path
import queue
import struct
import subprocess
import tempfile
import threading
import time
import wave

HTML = '''<!doctype html><style>
body { background: #e1e8ed; }
audio { position: absolute; left: 20px; top: 20px; width: 360px; height: 54px; }
input { position: absolute; left: 20px; top: 100px; }
</style><audio id="a" controls preload="metadata" src="mono24.wav"></audio>
<input id="text" value=""><script>
window.mediaErrors = [];
a.addEventListener('error', () => mediaErrors.push(a.error.message));
</script>'''


def fixtures(root):
    root.mkdir(parents=True, exist_ok=True)
    (root / 'index.html').write_text(HTML)
    for name, rate, channels, width in [
        ('mono24.wav', 24000, 1, 3),
        ('stereo24.wav', 48000, 2, 3),
        ('mono16.wav', 24000, 1, 2),
    ]:
        with wave.open(str(root / name), 'wb') as audio:
            audio.setparams((channels, width, rate, 0, 'NONE', 'NONE'))
            # Quiet deterministic PCM, four seconds. All data stays in a temp dir.
            audio.writeframes(b''.join(
                int(math.sin(i * 440 * math.tau / rate) * (1 << (width * 8 - 6)))
                .to_bytes(width, 'little', signed=True) * channels
                for i in range(rate * 4)))


class Helper:
    def __init__(self, executable, log):
        self.process = subprocess.Popen(
            [str(executable)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log)
        self.replies = queue.Queue()
        self.frame = None
        self.frames = 0
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read_exact(self, length):
        result = bytearray()
        while len(result) < length:
            part = self.process.stdout.read(length - len(result))
            if not part:
                raise EOFError('helper closed its output')
            result.extend(part)
        return bytes(result)

    def read(self):
        try:
            while True:
                kind, page, length = struct.unpack('<cII', self.read_exact(9))
                data = self.read_exact(length)
                if kind == b'F':
                    self.frame = data
                    self.frames += 1
                else:
                    self.replies.put((kind, page, data))
        except EOFError as error:
            self.replies.put(error)

    def send(self, command, **values):
        data = json.dumps(dict(cmd=command, id=1, **values)).encode()
        self.process.stdin.write(struct.pack('<I', len(data)) + data)
        self.process.stdin.flush()

    def evaluate(self, script):
        self.send('eval', script=script)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            reply = self.replies.get(timeout=max(.01, deadline - time.monotonic()))
            if isinstance(reply, Exception):
                raise reply
            kind, page, data = reply
            if kind == b'J' and page == 1:
                return json.loads(data)
            if kind == b'E':
                raise AssertionError(data.decode())
        raise TimeoutError('no JavaScript evaluation reply')

    def click(self, x, y):
        self.send('move', x=x, y=y)
        self.send('down', x=x, y=y, button=1)
        self.send('up', x=x, y=y, button=1)

    def state(self):
        return self.evaluate('typeof a === \"undefined\" ? {ready:0,t:0} : ({t:a.currentTime, duration:a.duration, ready:a.readyState,'
                             'network:a.networkState, paused:a.paused,'
                             'error:a.error && a.error.message, errors:mediaErrors})')

    def close(self):
        if self.process.poll() is None:
            self.send('shutdown')
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)
                raise
        self.reader.join(timeout=2)
        assert self.process.returncode == 0, self.process.returncode


def wait_for(probe, predicate, description, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = probe()
        if predicate(value):
            return value
        time.sleep(.05)
    detail = repr(value) if not isinstance(value, bytes) else f'{len(value)} bytes, header={value[:12]!r}'
    raise AssertionError(f'{description}: last value {detail}')


def check(executable, root, url):
    log_path = root / 'helper-stderr.log'
    with log_path.open('w+') as log:
        helper = Helper(executable, log)
        try:
            helper.send('create')
            helper.send('load', url=url)
            wait_for(lambda: helper.evaluate('document.readyState'),
                     lambda s: s in ('interactive', 'complete'), 'HTML load')
            # The original bug never leaves NETWORK_NO_SOURCE and never fetches WAV.
            wait_for(helper.state, lambda s: s['ready'] >= 2, 'media preload')
            wait_for(lambda: helper.frame,
                     lambda f: f is not None and len(set(f[12:])) > 8, 'painted frame')
            for name in ('mono24.wav', 'stereo24.wav', 'mono16.wav'):
                helper.evaluate(f'a.pause(); a.src={json.dumps(name)}; a.load(); true')
                wait_for(helper.state, lambda s: s['ready'] >= 2, f'{name} loaded')
                # Use the exact mouse protocol forwarded by GPUI to the native Play control.
                helper.click(45, 47)
                state = wait_for(helper.state, lambda s: s['t'] > .3, f'{name} playback')
                assert not state['paused'] and state['error'] is None and not state['errors'], state
                assert abs(state['duration'] - 4) < .01, state
                print(json.dumps(dict(file=name, **state)), flush=True)
                helper.evaluate('a.currentTime=2; true')
                wait_for(helper.state, lambda s: s['t'] > 2.2, f'{name} seek and resume')
                helper.evaluate('a.pause(); true')

            helper.click(50, 112)
            wait_for(lambda: helper.evaluate('document.activeElement.id'),
                     lambda v: v == 'text', 'input focus')
            helper.send('commit', text='embedded input')
            wait_for(lambda: helper.evaluate('text.value'),
                     lambda v: v == 'embedded input', 'input after rehosting')
            helper.evaluate('document.body.style.background="#123456"; true')
            wait_for(lambda: helper.frame,
                     lambda f: f[-4:] == bytes((0x56, 0x34, 0x12, 0xff)), 'repainted frame')
            helper.send('resize', width=640, height=400, scale=1.5)
            wait_for(lambda: helper.frame,
                     lambda f: struct.unpack('<IIf', f[:12]) == (640, 400, 1.5), 'scaled/resized frame')
            helper.send('visible', value=0)
            time.sleep(.2)
            helper.send('visible', value=1)
            helper.evaluate('a.src="stereo24.wav"; a.load(); true')
            wait_for(helper.state, lambda s: s['ready'] >= 2, 'media after hide/show')
            helper.click(45, 47)
            state = wait_for(helper.state, lambda s: s['t'] > .3, 'playback after hide/show')
            assert state['error'] is None and not state['errors'], state
            print(json.dumps(dict(check='hide/show', **state)), flush=True)
            helper.send('close')
            helper.send('create')
            helper.send('load', url=url)
            wait_for(helper.state, lambda s: s['ready'] >= 2, 'recreated page media')
            helper.send('close')
        finally:
            helper.close()
        log.seek(0)
        errors = log.read()
        assert 'CRITICAL' not in errors and 'GStreamer-ERROR' not in errors, errors
    print(f'PASS: native controls, 3 WAV formats, seek, painting, input, resize, hide/show, recreate; {url}', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--helper', type=Path, required=True)
    parser.add_argument('--root', type=Path)
    parser.add_argument('--url', help='Use an existing LocalPage server instead of Python HTTP')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='power-webkit-audio-') as temporary:
        root = args.root or Path(temporary)
        fixtures(root)
        if args.url:
            check(args.helper, root, args.url)
        else:
            handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(root))
            server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), handler)
            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                check(args.helper, root, f'http://127.0.0.1:{server.server_port}/index.html')
            finally:
                server.shutdown()
                server.server_close()
                worker.join(timeout=2)


if __name__ == '__main__':
    main()
