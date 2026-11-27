ALTER TABLE member_capability DROP CONSTRAINT member_capability_capability_check,
    ADD CHECK (capability IN ('catalog.manage','opening.import','opening.approve','opening.post','opening.read','recall.contact.read'));
