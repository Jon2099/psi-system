use super::*;

pub(super) fn account_status(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation { data, .. } = *check;
    out.add(
        "账号状态".into(),
        &local_status(&data["status"]),
        None,
        false,
    );
    Ok(())
}

pub(super) fn organization_roles(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call,
        data,
        org,
        payload,
        ..
    } = *check;
    if payload["org_id"] != json!(org)
        || payload["active"] != true
        || data["coverage"] != "complete"
    {
        return Err(Error::Unavailable);
    }
    let roles: Vec<String> =
        serde_json::from_value(payload.get("roles").ok_or(Error::SourceMissing)?.clone())
            .map_err(|_| Error::Unavailable)?;
    let roles = roles
        .iter()
        .map(|role| {
            if role.is_empty()
                || role.len() > 64
                || !role
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return Err(Error::Unavailable);
            }
            Ok(organization_role_label(role))
        })
        .collect::<Result<BTreeSet<_>, Error>>()?;
    let label = match call.tool {
        Tool::PsiSelfOrganization => "进销存角色",
        _ => "财务角色",
    };
    let value = if roles.is_empty() {
        "未分配角色".to_owned()
    } else {
        roles.into_iter().collect::<Vec<_>>().join("、")
    };
    out.add(label.into(), &json!(value), None, false);
    Ok(())
}

pub(super) fn member_scope(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation { call, payload, .. } = *check;
    if payload["member_id"] != call.args["member_id"] {
        return Err(Error::Unavailable);
    }
    for value in rows(&payload["roles"]) {
        out.add("成员岗位".into(), value, None, false);
    }
    if let Some(enabled) = payload["enabled"].as_bool() {
        out.add(
            "成员状态".into(),
            &json!(if enabled { "有效" } else { "停用" }),
            None,
            false,
        );
    }
    for value in rows(&payload["warehouse_ids"]) {
        out.add("可见仓库".into(), value, None, false);
    }
    Ok(())
}
