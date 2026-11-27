WITH snapshot AS (
    SELECT jsonb_build_object('alert',to_jsonb(a),'deliveries',coalesce((
        SELECT jsonb_agg(to_jsonb(d) ORDER BY channel,target_ref) FROM alert_delivery d
        WHERE (d.org_id,d.alert_id)=(a.org_id,a.id)
    ),'[]'::jsonb)) AS body
    FROM alert a WHERE (a.org_id,a.id)=($1,$2)
)
INSERT INTO psi_archive.alert(org_id,alert_id,evidence,evidence_sha256)
SELECT $1,$2,body,sha256(convert_to(body::text,'UTF8')) FROM snapshot
