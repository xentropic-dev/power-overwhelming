# Embedded audio regression check

HTML artifacts use a loopback `LocalPage` server, including when the published
artifact is a local file. Relative media URLs therefore use HTTP, not `file://`.
The server supplies a MIME type and supports single HTTP byte ranges for both
file-backed assets and plugin assets loaded through their mount grant.

## Causes and fix

Two independent defects affected media loading and playback in #175:

1. WebKitGTK 2.54.1 excludes `GtkOffscreenWindow` from its in-window activity
   state. `WebPage::updateIsInWindow` keeps `Page::canStartMedia` false outside a
   window. `MediaElementSession::pageAllowsDataLoading` consequently blocks HTML
   media resource selection, before any WAV request. `canPlayType("audio/wav")`
   can still return `maybe`, and `play()` can stay pending without a media error.
   Changing the autoplay gesture setting does not release this page-consent gate.
2. Once loading is enabled, WebKit can request a byte range during loading or
   seeking. `LocalPage` previously returned the entire file with status 200 for
   every request. The actual route regression reproduced a media error on seek:
   `Received unexpected 200 HTTP status code for range request`. A Python HTTP
   server alone did not expose this failure, so it is essential to exercise the
   real asset server as well as the helper.

Upstream implementation:

- [WebKitWebViewBase hierarchy tracking](https://github.com/WebKit/WebKit/blob/webkitgtk-2.54.1/Source/WebKit/UIProcess/API/gtk/WebKitWebViewBase.cpp)
- [WebPage window activity and media consent](https://github.com/WebKit/WebKit/blob/webkitgtk-2.54.1/Source/WebKit/WebProcess/WebPage/WebPage.cpp)
- [MediaElementSession resource loading gate](https://github.com/WebKit/WebKit/blob/webkitgtk-2.54.1/Source/WebCore/html/MediaElementSession.cpp)

The helper now hosts WebKit in a `GtkWindow` whose native GDK window is realized
for activity/monitor tracking but never mapped. Only its child GDK offscreen
surface is mapped. GPUI still owns the visible window and input, and the helper
still sends CPU-addressable frames through the same protocol. The offscreen
surface's embedder is the native host so GDK can resolve monitor/coordinates.
Resize explicitly allocates the offscreen child because the unmapped native host
cannot supply configure events.

`LocalPage` returns 206 with Content-Range and a bounded body for single ranges,
416 with `bytes */size` for unsatisfiable ranges, and advertises Accept-Ranges.
Files stay streamed; plugin assets are still read through their existing grant.
Suffix/open-ended ranges work; reversed or out-of-bounds ranges return 416.
Unsupported multipart or unparseable ranges are ignored with a full 200 response.
Conditional ranges (`If-Range`) also receive a full response, because the server
does not provide validators to establish a matching resource version. HEAD sends
full-resource headers without a body. No HTML rewriting, alternate player,
autoplay override or codec substitution is involved.

## Run the checks

The test needs Python 3, a GTK display, WebKitGTK 4.1 and its GStreamer runtime.
WAV PCM playback needs the `wavparse` plugin (GStreamer good plugins), playback,
audioconvert/audioresample and a working audio sink such as PulseAudio/PipeWire.
Other formats still require their own plugins. `gst-inspect-1.0 wavparse` and `gst-inspect-1.0 playbin`
can help check availability; a source change cannot supply missing OS codecs.

Run the ignored integration test against the production helper bytes and both
actual `LocalPage` routes (folder and mount-granted plugin document):

```sh
nice -n 15 env CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 G_DEBUG=fatal-criticals \
  mise exec zig@0.17.1 -- cargo test -p power-overwhelming --bin power \
  embedded_audio_plays_through_local_page_routes -- --ignored --nocapture
```

A faster standalone helper check uses a Python HTTP server with full 200 file
responses. It does not replace the integration test of Power's asset routes:

```sh
nice -n 15 cc vendor/webkit/helper.c -o /tmp/power-webkit-audio \
  $(pkg-config --cflags --libs webkit2gtk-4.1 json-glib-1.0)
nice -n 15 env G_DEBUG=fatal-criticals python3 scripts/check-webkit-audio.py \
  --helper /tmp/power-webkit-audio
# For X11, use GDK_BACKEND=x11 xvfb-run -a before python3.
```

The harness generates quiet, four-second PCM WAVs: 24 kHz mono PCM24, 48 kHz
stereo PCM24, and 24 kHz mono PCM16. It presses the native Play control using the
same mouse commands as GPUI, requires time advancement and no media errors,
then checks seeking/resuming, nonblank frames, text input, resize, hide/show,
and close/recreate. Temporary files are removed by default; `--root PATH`
retains the generated fixtures and helper stderr for diagnosis.

After installing a build containing the fix, close and reopen the Power GUI
(and therefore its embedded helper) to activate it. The validation commands do
not install packages or restart the running app or daemon.

## Recorded verification (2026-11-30)

Host: Linux, WebKitGTK 4.1 **2.54.1**, GStreamer **1.28.8**, existing system
plugins/audio sink. No packages were installed. Baseline source: `6b70719`.

| Configuration | Observed result |
| --- | --- |
| Original helper, ordinary relative PCM24 WAV | No WAV fetch; `t=0`, `ready=0`, `network=3`, no media error; preload timed out |
| New host, original LocalPage response | Native Play advanced; seek failed with `Received unexpected 200 HTTP status code for range request` |
| New host + range responses, file-backed LocalPage | PCM24 mono `t=0.323853`, PCM24 stereo `t=0.328128`, PCM16 mono `t=0.331867`; all `ready=4`, no media errors; seek/resume passed |
| New host + range responses, mount-granted document | PCM24 mono `t=0.336042`, PCM24 stereo `t=0.329253`, PCM16 mono `t=0.335364`; all `ready=4`, no media errors; seek/resume passed |

The integration run completed **4 passed, 0 failed**, including the existing
mount-boundary check, range parsing/bounds, HTTP response bodies/headers on both
routes, and actual embedded media playback. The helper harness also passed on
Wayland and X11/Xvfb with `G_DEBUG=fatal-criticals`, testing native-control clicks,
painting/repainting, text input, 1.5x scaled resize, hide/show and close/recreate.
This is automated playback/time-advancement evidence, not a manual listening
check in the user's running GUI. That GUI was left running unchanged.
