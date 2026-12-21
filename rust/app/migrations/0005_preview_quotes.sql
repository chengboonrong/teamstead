-- U2 (ADR-126): a submission must match the balance its preview quoted. NULL marks a
-- preview made before this revision; submit rejects it, and the client previews again.
ALTER TABLE leave_previews ADD COLUMN remaining_before NUMERIC(5,1);
