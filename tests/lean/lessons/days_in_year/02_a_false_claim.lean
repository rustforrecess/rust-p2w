-- "Every year divisible by 4 has 366 days." Lean refuses, and the
-- counterexample is a real year.
theorem div4_is_leap (y : Int) (h : y % 4 = 0) : days_in_year y = 366 := by
  unfold days_in_year
  omega
