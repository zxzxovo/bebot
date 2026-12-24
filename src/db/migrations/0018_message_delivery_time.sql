-- Old deliveries have no trustworthy receipt time; leave them NULL.
ALTER TABLE messages ADD COLUMN delivered_at TEXT;
