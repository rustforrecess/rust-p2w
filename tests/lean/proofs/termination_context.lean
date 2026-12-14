-- How Lean lists parameters in a termination goal (measured): those every
-- call passes unchanged first, and only if the body uses them otherwise
-- (b in f, not in g); then the ones the calls change.
def f (a b c : Int) : Int :=
  if a ≤ 0 then c else f (a - 1) b (c + b)
termination_by a.toNat
decreasing_by
  trace_state
  all_goals omega

def g (a b c : Int) : Int :=
  if c ≤ 0 then a else g (a + 1) b (c - 1)
termination_by c.toNat
decreasing_by
  trace_state
  all_goals omega

def h (a b : Int) : Int :=
  if a ≤ 0 then b else h (a - 1) (b + 1)
termination_by a.toNat
decreasing_by
  trace_state
  all_goals omega
