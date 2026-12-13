-- The remainder is 0 or 1, for negative numbers too.
theorem parity_range (n : Int) : parity n = 0 ∨ parity n = 1 := by
  unfold parity
  omega
