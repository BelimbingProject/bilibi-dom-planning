-- Setup and run each have four decimal places. Their sum can need one
-- more integer digit than either routing value, even for unscheduled jobs.
ALTER TABLE planning_sequencing_jobs
  ALTER COLUMN minutes TYPE numeric(21, 4),
  ALTER COLUMN changeover_minutes TYPE numeric(21, 4);
