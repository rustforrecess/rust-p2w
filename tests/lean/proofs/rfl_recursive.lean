-- Lean won't compute a recursive definition inside a proof: rfl fails.
def fact (n : Int) : Int :=
  if n ≤ 0 then 1 else n * fact (n - 1)
termination_by n.toNat
decreasing_by all_goals omega

#eval fact 3

theorem fact3 : fact 3 = 6 := by
  rfl
