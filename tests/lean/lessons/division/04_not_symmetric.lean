-- "Half of -n is minus half of n." It sounds obvious. Is it?
theorem halve_neg (n : Int) : halve (-n) = -halve n := by
  unfold halve
  omega
