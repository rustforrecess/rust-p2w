-- Two changing parameters are named after the function's (a✝ b✝); the
-- unrelated k and _hk stay on top.
def walk (a b : Int) : Int :=
  if a ≤ 0 then
    b
  else
    walk (a - 1) (b + 2)
termination_by a.toNat
decreasing_by all_goals omega

theorem walk_ge (a b : Int) (k : Int) (_hk : k ≥ 0) (hb : b ≥ 0) : walk a b ≥ 0 := by
  fun_induction walk a b
  trace_state
  all_goals omega
