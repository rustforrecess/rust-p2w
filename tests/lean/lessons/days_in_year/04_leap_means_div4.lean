-- Going backwards: a 366-day year is divisible by 4. The fact is about
-- the hypothesis this time, so unfold it there.
theorem leap_div4 (y : Int) (h : days_in_year y = 366) : y % 4 = 0 := by
  unfold days_in_year at h
  trace_state
  omega
