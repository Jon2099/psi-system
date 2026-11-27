-- Fine-grained implementation and archive permissions have no implicit business role.
CREATE TABLE member_capability (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    capability text NOT NULL CHECK (capability IN ('catalog.manage','opening.import','opening.approve','opening.post','opening.read')),
    PRIMARY KEY (org_id,member_id,capability),
    FOREIGN KEY (org_id,member_id) REFERENCES member(org_id,id)
);
