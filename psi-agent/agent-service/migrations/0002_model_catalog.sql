CREATE TABLE agent_model_catalog (
    source text PRIMARY KEY,
    revision bigint NOT NULL CHECK (revision > 0),
    definition jsonb NOT NULL CHECK (jsonb_typeof(definition) = 'object'),
    credential_digests jsonb NOT NULL CHECK (jsonb_typeof(credential_digests) = 'object')
);
