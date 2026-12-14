-- What can be proved without computing: for n ≤ 0, fact n is 1.
theorem fact_of_nonpos (n : Int) (h : n ≤ 0) : fact n = 1 := by
  unfold fact
  trace_state
  split
  · rfl
  · omega
