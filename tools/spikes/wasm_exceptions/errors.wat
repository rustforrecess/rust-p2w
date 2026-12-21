;; The Wasm exceptions spike (docs/EXCEPTIONS.md, "The Wasm exceptions
;; spike"): what codegen would emit for `try`, written by hand.
;;
;; One tag carries every Python error. A `try` is a `try_table` that catches
;; that tag only: never `catch_all`, never `exnref`. So anything that is not
;; a Python error (a trap, running out of fuel, a failing host) must go
;; straight past it. A handler that wrongly runs prints 99.
(module
  (import "env" "print" (func $print (param i32)))
  (import "env" "host_fails" (func $host_fails))

  ;; An error is its class, message code, value and line; no text is made.
  (type $ERROR (struct (field $class i32) (field $code i32)
                       (field $value (ref null any)) (field $line i32)))
  (tag $error (param (ref $ERROR)))

  ;; Classes are numbered so a class and everything below it is one range:
  ;; LookupError 4..6 holds IndexError 5 and KeyError 6; ValueError is 7.
  (func $is (param $e (ref $ERROR)) (param $lo i32) (param $hi i32) (result i32)
    (i32.le_u (i32.sub (struct.get $ERROR $class (local.get $e)) (local.get $lo))
              (i32.sub (local.get $hi) (local.get $lo))))

  (func $raise (param $class i32) (param $value i32) (param $line i32)
    (throw $error (struct.new $ERROR (local.get $class) (i32.const 121)
                                     (ref.i31 (local.get $value)) (local.get $line))))

  (func $value (param $e (ref $ERROR)) (result i32)
    (i31.get_s (ref.cast (ref i31) (struct.get $ERROR $value (local.get $e)))))

  ;; Raises IndexError when $n is 0; $outer adds a call between.
  (func $read (param $n i32) (result i32)
    (if (i32.eqz (local.get $n)) (then (call $raise (i32.const 5) (i32.const 42) (i32.const 3))))
    (local.get $n))
  (func $outer (param $n i32) (result i32)
    (i32.add (call $read (local.get $n)) (i32.const 1)))

  ;; The body finishes: the handler doesn't run. Prints 8.
  (func (export "no_error")
    (block $caught (result (ref $ERROR))
      (try_table (catch $error $caught)
        (call $print (call $outer (i32.const 7))))
      (return))
    (drop) (call $print (i32.const 99)))

  ;; Caught two calls up, with its value and line. Prints 42 3.
  (func (export "through_calls") (local $e (ref null $ERROR))
    (block $caught (result (ref $ERROR))
      (try_table (catch $error $caught)
        (call $print (call $outer (i32.const 0))))
      (return))
    (local.set $e)
    (call $print (call $value (ref.as_non_null (local.get $e))))
    (call $print (struct.get $ERROR $line (local.get $e))))

  ;; except KeyError inside except LookupError. No clause matches inside, so
  ;; the same error is thrown on. Prints 1.
  (func (export "no_match_goes_outward") (local $e (ref null $ERROR))
    (block $caught_outside (result (ref $ERROR))
      (try_table (catch $error $caught_outside)
        (block $caught (result (ref $ERROR))
          (try_table (catch $error $caught)
            (drop (call $outer (i32.const 0))))
          (return))
        (local.set $e)
        (if (call $is (ref.as_non_null (local.get $e)) (i32.const 6) (i32.const 6))
          (then (call $print (i32.const 99)) (return)))
        (throw $error (ref.as_non_null (local.get $e))))
      (unreachable))
    (local.set $e)
    (call $print (call $is (ref.as_non_null (local.get $e)) (i32.const 4) (i32.const 6))))

  ;; `finally` with an error on its way out: run it, throw the same error on.
  ;; The line is still the first one. Prints 10 3.
  (func $cleans_up (local $e (ref null $ERROR))
    (block $caught (result (ref $ERROR))
      (try_table (catch $error $caught)
        (drop (call $outer (i32.const 0))))
      (call $print (i32.const 10))
      (return))
    (local.set $e)
    (call $print (i32.const 10))
    (throw $error (ref.as_non_null (local.get $e))))
  (func (export "finally_then_outward") (local $e (ref null $ERROR))
    (block $caught (result (ref $ERROR))
      (try_table (catch $error $caught) (call $cleans_up))
      (return))
    (local.set $e)
    (call $print (struct.get $ERROR $line (local.get $e))))

  ;; An uncaught error: the entry point prints the message, then stops.
  ;; Prints 10 5 (the class), then traps.
  (func (export "uncaught") (local $e (ref null $ERROR))
    (block $caught (result (ref $ERROR))
      (try_table (catch $error $caught) (call $cleans_up))
      (return))
    (local.set $e)
    (call $print (struct.get $ERROR $class (local.get $e)))
    (unreachable))

  ;; None of these is a Python error, so 99 must never print.
  (func $around (param $which i32)
    (block $caught (result (ref $ERROR))
      (try_table (catch $error $caught)
        (if (i32.eq (local.get $which) (i32.const 0)) (then (unreachable)))
        (if (i32.eq (local.get $which) (i32.const 1))
          (then (drop (i32.div_s (i32.const 1) (i32.const 0)))))
        (if (i32.eq (local.get $which) (i32.const 2)) (then (drop (call $forever (i32.const 0)))))
        (if (i32.eq (local.get $which) (i32.const 3)) (then (call $host_fails)))
        (if (i32.eq (local.get $which) (i32.const 4)) (then (loop $spin (br $spin)))))
      (return))
    (drop) (call $print (i32.const 99)))
  (func $forever (param $n i32) (result i32)
    (i32.add (call $forever (i32.add (local.get $n) (i32.const 1))) (i32.const 1)))
  (func (export "trap_passes") (call $around (i32.const 0)))
  (func (export "division_trap_passes") (call $around (i32.const 1)))
  (func (export "deep_recursion_passes") (call $around (i32.const 2)))
  (func (export "host_failure_passes") (call $around (i32.const 3)))
  (func (export "out_of_fuel_passes") (call $around (i32.const 4)))

  ;; Costs: the same loop with no `try`, with one entered each time round,
  ;; and with an error raised and caught each time.
  (func (export "time_plain") (param $n i32) (local $sum i32)
    (loop $again
      (local.set $sum (i32.add (local.get $sum) (call $outer (local.get $n))))
      (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
    (call $print (i32.eqz (local.get $sum))))
  (func (export "time_try") (param $n i32) (local $sum i32)
    (loop $again
      (block $next
        (block $caught (result (ref $ERROR))
          (try_table (catch $error $caught)
            (local.set $sum (i32.add (local.get $sum) (call $outer (local.get $n)))))
          (br $next))
        (drop))
      (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
    (call $print (i32.eqz (local.get $sum))))
  (func (export "time_raise") (param $n i32) (local $caught_count i32)
    (loop $again
      (block $next
        (block $caught (result (ref $ERROR))
          (try_table (catch $error $caught) (drop (call $outer (i32.const 0))))
          (br $next))
        (drop)
        (local.set $caught_count (i32.add (local.get $caught_count) (i32.const 1))))
      (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
    (call $print (local.get $caught_count))))
