-- Lean accepted the loop after proving that n - i, counted with negatives
-- as 0, goes down at every pass. This is that goal.
example (n i : Int) (h : i < n) : (n - (i + 1)).toNat < (n - i).toNat := by
  trace_state
  omega
