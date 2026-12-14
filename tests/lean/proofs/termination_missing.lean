-- No measure: Int has no structural recursion, so Lean can't see this ends.
def fact (n : Int) : Int :=
  if n ≤ 0 then 1 else n * fact (n - 1)
