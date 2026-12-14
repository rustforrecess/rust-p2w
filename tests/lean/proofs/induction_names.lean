-- The names come from the function, not the theorem (p q become a✝ b✝).
def walk (a b : Int) : Int :=
  if a ≤ 0 then
    b
  else
    walk (a - 1) (b + 2)
termination_by a.toNat
decreasing_by all_goals omega

theorem walk_ge (p q : Int) (hq : q ≥ 0) (h1 : p ≥ 0) : walk p q ≥ 0 := by
  fun_induction walk p q
  trace_state
  all_goals omega

def count (n : Int) : Int :=
  if n ≤ 0 then
    0
  else
    1 + count (n - 1)
termination_by n.toNat
decreasing_by all_goals omega

theorem count_ge (m : Int) (h : m ≥ 0) : count m ≥ 0 := by
  fun_induction count m
  trace_state
  all_goals omega
