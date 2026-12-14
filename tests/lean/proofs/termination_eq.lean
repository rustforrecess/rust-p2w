-- What p2w lean writes for `if n == 0: return 1` / `return n * fact(n - 1)`.
-- Python recurses forever for n = -1 (RecursionError); Lean refuses the
-- definition, and the counterexample is that n.
def fact (n : Int) : Int :=
  if n = 0 then
    1
  else
    n * fact (n - 1)
termination_by n.toNat
decreasing_by all_goals omega
