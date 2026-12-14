def fib (n : Int) : Int :=
  if n ≤ 1 then n else fib (n - 1) + fib (n - 2)
termination_by n.toNat
decreasing_by all_goals omega

#eval fib 10
#eval fib (-4)
