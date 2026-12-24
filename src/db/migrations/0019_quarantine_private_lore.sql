-- Remember private provenance even after the source conversation is removed.
ALTER TABLE group_lore ADD COLUMN private_source INTEGER NOT NULL DEFAULT 0;

UPDATE group_lore
SET private_source = 1
WHERE EXISTS (
    SELECT 1 FROM conversations c
    WHERE c.is_group = 0 AND (
        c.id = trim(group_lore.conversation_id)
        OR (NULLIF(trim(group_lore.conversation_id), '') IS NULL
            AND c.channel = group_lore.channel
            AND lower(trim(c.title)) = lower(trim(group_lore.group_name)))
    )
);

CREATE TRIGGER quarantine_private_lore_before_conversation_delete
BEFORE DELETE ON conversations
WHEN OLD.is_group = 0
BEGIN
    UPDATE group_lore SET private_source = 1
    WHERE trim(conversation_id) = OLD.id
       OR (NULLIF(trim(conversation_id), '') IS NULL AND channel = OLD.channel
           AND lower(trim(group_name)) = lower(trim(OLD.title)));
END;
