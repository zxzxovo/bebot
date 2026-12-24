-- Migration 0013: persist the real delivery result of assistant replies addressed to
-- external channels (Telegram / QQ).
--
-- delivery_status is one of pending / sent / partial / failed / unknown.
-- NULL means delivery is not tracked: web conversations and rows written before this
-- migration (legacy platform replies are treated as delivered so existing behaviour is
-- preserved). delivery_detail is a short human-readable note: which parts were confirmed,
-- or why the attempt failed / is unknown.
ALTER TABLE messages ADD COLUMN delivery_status TEXT;
ALTER TABLE messages ADD COLUMN delivery_detail TEXT;
