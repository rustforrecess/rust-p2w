-- The century rule: divisible by 100 but not by 400 means 365 days.
theorem century (y : Int) (h1 : y % 100 = 0) (h2 : y % 400 ≠ 0) :
    days_in_year y = 365 := by
  unfold days_in_year
  split
  · omega
  · trace_state
    omega
