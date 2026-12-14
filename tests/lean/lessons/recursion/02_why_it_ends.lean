-- Lean accepted fact only after proving its measure, n.toNat (n as a count,
-- negatives counting as 0), goes down at the recursive call. This is that goal.
example (n : Int) (h : ¬n ≤ 0) : (n - 1).toNat < n.toNat := by
  trace_state
  omega
