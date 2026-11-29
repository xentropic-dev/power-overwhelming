;; A single panel with one command. It renders the JSON from query.get-settings,
;; tries an undeclared capability on clicks, and subscribes to theme and timer events.
(module
  (import "power:plugin/query@0.2.0" "get-overview" (func $overview (param i32)))
  (import "power:plugin/query@0.2.0" "get-settings" (func $settings (param i32)))
  (import "power:plugin/timers@0.2.0" "start" (func $start-timer (param i32 i32)))
  (import "power:plugin/topics@0.2.0" "subscribe" (func $subscribe (param i32 i32)))

  (memory (export "memory") 1)
  ;; manifest at 0: name, version, mounts, commands, capabilities, settings.
  (data (i32.const 0)
    "\00\02\00\00\07\00\00\00"  ;; "fixture"
    "\10\02\00\00\03\00\00\00"  ;; "1.0"
    "\40\00\00\00\01\00\00\00"  ;; one mount at 64
    "\60\00\00\00\01\00\00\00"  ;; one command at 96
    "\90\00\00\00\01\00\00\00"  ;; one capability at 144
    "\01\00\00\00"                  ;; some(settings)
    "\00\02\00\00\07\00\00\00"  ;; settings key "fixture"
    "\90\02\00\00\2a\00\00\00") ;; defaults at 656
  (data (i32.const 64)
    "\20\02\00\00\04\00\00\00"  ;; mount id "main"
    "\30\02\00\00\07\00\00\00"  ;; title "Fixture"
    "\00")                            ;; panel mount
  (data (i32.const 96)
    "\40\02\00\00\0c\00\00\00"  ;; id "fixture.open"
    "\50\02\00\00\0c\00\00\00"  ;; title "Open fixture"
    "\60\02\00\00\16\00\00\00"  ;; description "Open the fixture panel"
    "\00\00\00\00\00\00\00\00\00\00\00\00"  ;; box scope
    "\98\00\00\00\01\00\00\00") ;; one key at 152
  (data (i32.const 144) "\04")        ;; timers capability
  (data (i32.const 152) "\80\02\00\00\01\00\00\00") ;; "o"

  ;; render result at 176: ok, one node at 208, zero styles.
  (data (i32.const 176) "\00\00\00\00\d0\00\00\00\01\00\00\00")
  ;; node at 208: no id, no style, not focusable, content tag 2 (text).
  ;; Text holds one run at 256, clip overflow, priority 0. The run is set by render.
  (data (i32.const 232) "\02\00\00\00\00\01\00\00\01\00\00\00")

  ;; Event results. Each successful result points at a single effect at the indicated offset.
  (data (i32.const 304) "\00\00\00\00\80\01\00\00\01\00\00\00") ;; 384
  (data (i32.const 320) "\00\00\00\00\90\01\00\00\01\00\00\00") ;; 400
  (data (i32.const 336) "\00\00\00\00\a0\01\00\00\01\00\00\00") ;; 416
  (data (i32.const 352) "\01")        ;; err, string filled in by on-event
  (data (i32.const 384) "\01\00\00\00\20\02\00\00\04\00\00\00") ;; open-mount("main")
  (data (i32.const 416) "\03\00\00\00\88\02\00\00\05\00\00\00") ;; focus("theme")

  (data (i32.const 512) "fixture")
  (data (i32.const 528) "1.0")
  (data (i32.const 544) "main")
  (data (i32.const 560) "Fixture")
  (data (i32.const 576) "fixture.open")
  (data (i32.const 592) "Open fixture")
  (data (i32.const 608) "Open the fixture panel")
  (data (i32.const 640) "o")
  (data (i32.const 648) "theme")
  (data (i32.const 656) "{\"label\":\"default\",\"nested\":{\"keep\":true}}")

  (global $next (mut i32) (i32.const 2048))
  (func (export "cabi_realloc") (param i32 i32) (param $align i32) (param $size i32) (result i32)
    (local $start i32)
    (local.set $start
      (i32.and (i32.add (global.get $next) (i32.sub (local.get $align) (i32.const 1)))
               (i32.sub (i32.const 0) (local.get $align))))
    (global.set $next (i32.add (local.get $start) (local.get $size)))
    (local.get $start))
  (func (export "manifest") (result i32) (i32.const 0))
  (func (export "configure") (param $json i32) (param $length i32) (result i32)
    ;; Make sure the query already sees the current settings during configure.
    (call $settings (i32.const 256))
    (if (i32.ne (i32.load (i32.const 260)) (local.get $length)) (then unreachable))
    (if (i32.ne (i32.load8_u (i32.load (i32.const 256))) (i32.load8_u (local.get $json))) (then unreachable))
    (call $start-timer (i32.const 50) (i32.const 704))
    (if (i32.load8_u (i32.const 704)) (then unreachable))
    (call $subscribe (i32.const 2) (i32.const 728)) ;; theme
    (if (i32.load8_u (i32.const 728)) (then unreachable))
    (i32.const 752)) ;; ok
  (func (export "render")
    (param i32 i32 i32 i32 f32 f32 i32 i32 i32 i32 i32 i32) (result i32)
    (call $settings (i32.const 256))
    (i32.const 176))
  (func (export "on-event")
    (param $has-context i32)
    (param i32 i32 i32 i32 f32 f32 i32 i32 i32 i32 i32 i32)
    (param $event i32) (param $value i32) (param $length i32) (result i32)
    (if (i32.eq (local.get $event) (i32.const 2)) ;; command, without context
      (then
        (if (local.get $has-context) (then unreachable))
        (if (i32.ne (local.get $length) (i32.const 12)) (then unreachable))
        (return (i32.const 304))))
    (if (i32.eq (local.get $event) (i32.const 3)) ;; click: probe a denied capability
      (then
        (call $overview (i32.const 800))
        (if (i32.ne (i32.load8_u (i32.const 800)) (i32.const 1)) (then unreachable))
        (i64.store (i32.const 356) (i64.load (i32.const 808)))
        (return (i32.const 352))))
    (if (i32.eq (local.get $event) (i32.const 6)) ;; timer
      (then
        (if (i32.ne (local.get $value) (i32.load (i32.const 708))) (then unreachable))
        (return (i32.const 320))))
    (if (i32.eq (local.get $event) (i32.const 7)) ;; topic
      (then
        (if (i32.ne (local.get $value) (i32.const 2)) (then unreachable))
        (return (i32.const 336))))
    (i32.const 752)) ;; ok([])
)
