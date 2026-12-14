-- The same function with `if n == 0:`, as p2w lean writes it. In Python,
-- fact(-1) never reaches 0 and stops with RecursionError. Lean refuses it.
def fact_eq (n : Int) : Int :=
  if n = 0 then
    1
  else
    n * fact_eq (n - 1)
termination_by n.toNat
decreasing_by all_goals omega
