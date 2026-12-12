-- The claim clamp was written for: the answer is never below lo or above hi.
theorem clamp_between (x lo hi : Int) (h : lo ≤ hi) :
    lo ≤ clamp x lo hi ∧ clamp x lo hi ≤ hi := by
  unfold clamp
  trace_state
  split
  · trace_state
    omega
  · split
    · trace_state
      omega
    · trace_state
      omega
