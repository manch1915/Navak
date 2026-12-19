;; Permission-free guest. Its panel displays how many palette calls reached the instance.
(module
  (memory (export "memory") 1)
  (global $heap (mut i32) (i32.const 1024))
  (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
    (local $ptr i32)
    (local.set $ptr (i32.and (i32.add (global.get $heap) (i32.const 15)) (i32.const -16)))
    (global.set $heap (i32.add (local.get $ptr) (local.get 3)))
    (local.get $ptr))

  ;; Register only "check". The signed manifest also declares "dormant".
  (func (export "activate") (result i32) (i32.const 128))
  (data (i32.const 132) "\90\00\00\00\01\00\00\00")
  (data (i32.const 144) "\c8\00\00\00\05\00\00\00\cd\00\00\00\05\00\00\00")
  (data (i32.const 200) "checkCheck")

  (func (export "run-command") (param i32 i32 i32 i32) (result i32)
    ;; Palette commands receive an empty JSON object.
    (if (i32.ne (local.get 3) (i32.const 2)) (then unreachable))
    (if (i32.ne (i32.load16_u (local.get 2)) (i32.const 32123)) (then unreachable))
    (i32.store8 (i32.const 96) (i32.add (i32.load8_u (i32.const 96)) (i32.const 1)))
    (i32.const 0))

  (func (export "render-panel") (param i32 i32 i32 i32) (result i32) (i32.const 16))
  (data (i32.const 20) "\28\00\00\00\01\00\00\00")
  (data (i32.const 44) "\60\00\00\00\01\00\00\00")
  (data (i32.const 96) "0")
  (func (export "on-action") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32) (i32.const 0))
  (func (export "render-tool-card") (param i32 i32 i32 i32 i32 i32 i32 i32 i32) (result i32) (i32.const 0))
)
