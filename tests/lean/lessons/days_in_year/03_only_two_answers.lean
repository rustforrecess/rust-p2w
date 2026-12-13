-- Whatever the year, the answer is 365 or 366: no third possibility.
theorem two_answers (y : Int) : days_in_year y = 365 ∨ days_in_year y = 366 := by
  unfold days_in_year
  omega
