CREATE TABLE member_directory_ref (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    org_id uuid NOT NULL,
    caller_id uuid NOT NULL,
    caller_version bigint NOT NULL,
    target_id uuid NOT NULL,
    target_version bigint NOT NULL,
    expires_at timestamptz NOT NULL DEFAULT (now() + interval '5 minutes'),
    FOREIGN KEY (org_id, caller_id) REFERENCES member(org_id, id),
    FOREIGN KEY (org_id, target_id) REFERENCES member(org_id, id)
);
CREATE INDEX member_directory_ref_expiry ON member_directory_ref(expires_at);
