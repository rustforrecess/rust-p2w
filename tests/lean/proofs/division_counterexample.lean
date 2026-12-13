-- False: 100 is divisible by 4 but not by 400.
theorem div4_div400 (y : Int) (h : y % 4 = 0) : y % 400 = 0 := by
  omega
