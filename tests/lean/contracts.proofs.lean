-- The promises of contracts.py that unfolding and `omega` settle, each
-- stated exactly as `p2w lean` states it (a test in src/lean.rs keeps the
-- two in step). tools/lean_prove_diff.py puts them after `p2w lean
-- contracts.py` and checks the file in real Lean and in `p2w prove`.

theorem after_trip_ensures (battery drain : Int) (h : battery ≥ 0) (h2 : drain ≥ 0) : after_trip battery drain ≥ 0 ∧ after_trip battery drain ≤ battery := by
  unfold after_trip
  omega

theorem faster_wheel_ensures (left right : Int) : faster_wheel left right ≥ left ∧ faster_wheel left right ≥ right := by
  unfold faster_wheel
  omega

theorem keep_within_ensures (reading low high : Int) (h : low ≤ high) : low ≤ keep_within reading low high ∧ keep_within reading low high ≤ high := by
  unfold keep_within
  omega

theorem there_and_back_ensures (steps : Int) : there_and_back steps % 2 = 0 := by
  unfold there_and_back
  omega

theorem throttle_ensures (speed : Int) : throttle speed ≥ 0 := by
  unfold throttle
  omega

theorem throttle_ensures2 (speed : Int) : throttle speed ≤ 100 := by
  unfold throttle
  omega

