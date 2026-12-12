-- omega treats Int.fdiv as an opaque term, so this true fact is out of its
-- reach in both: a lesson about what a tactic can see.
theorem floor_times_two (a : Int) : Int.fdiv a 2 * 2 ≤ a := by
  omega
