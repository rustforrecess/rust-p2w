-- The same claim without `h : lo ≤ hi`. Which inputs break it?
theorem clamp_between_no_h (x lo hi : Int) :
    lo ≤ clamp x lo hi ∧ clamp x lo hi ≤ hi := by
  unfold clamp
  omega
