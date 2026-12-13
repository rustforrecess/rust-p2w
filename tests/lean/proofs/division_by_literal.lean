-- `%` and `/` by a number: omega knows what they mean (0 ≤ x - k·(x / k) < k).
theorem div400_div4 (y : Int) (h : y % 400 = 0) : y % 4 = 0 := by
  omega

theorem digit_range (n : Int) : 0 ≤ n % 10 ∧ n % 10 ≤ 9 := by
  omega

theorem tens_back (n : Int) : 10 * (n / 10) + n % 10 = n := by
  omega

#eval (-7) / 2
#eval (-7) % 2
#eval 7 % 0
#eval 7 / 0
