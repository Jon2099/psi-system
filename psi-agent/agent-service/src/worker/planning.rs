use super::*;

impl Worker {
    pub(super) async fn plan(
        &self,
        run: &Run,
        credential: &Credential,
        operation: &AdmissionOperation,
    ) -> Result<(Plan, Option<PlanRevision>), Error> {
        let mut turn = turn::PreparedTurn::new(&run.input.0, run.contract_version);
        let task_versions = run.contract_version >= db::TASK_VERSION_CONTRACT;
        let reply_to = turn.input.reply_to_run_id;
        let history_contract = run.contract_version.max(db::CLARIFICATION_CONTRACT);
        let supported = &db::SUPPORTED_CONTRACTS
            [..db::SUPPORTED_CONTRACTS.partition_point(|version| *version <= history_contract)];
        let review = self.content(run, "plan_history")?;
        let history = self.history(run, credential, operation, turn.input.start_new_task);
        if let Some(target) = turn.recall.take() {
            return self
                .recall_plan(&history, turn.input, supported, &review, target)
                .await;
        }
        let interpreting = turn.uses_classifier(self.models.configured(run.org_id));
        let implicit_lookup = turn.looks_up_previous(run.contract_version);
        let last_business = if implicit_lookup {
            previous_turn(&self.db, run, supported, false, None, true, true).await?
        } else {
            None
        };
        let candidate = last_business.as_ref().and_then(|turn| {
            let plan = turn.visible_plan(&review)?;
            (!plan.calls.is_empty()
                && plan
                    .calls
                    .iter()
                    .all(|call| call.tool.delegated_scopes(&credential.scopes).is_some()))
            .then_some((turn, plan))
        });
        let output = if interpreting {
            let metrics = (run.contract_version >= db::ANALYSIS_CONTRACT)
                .then(|| business::analysis::catalog(&credential.scopes));
            let continuation = candidate.map(|(turn, plan)| ContinuationContext {
                summary: plan.continuation_summary(),
                history_revision: turn.history_revision,
                policy_revision: review.version(),
            });
            self.models
                .infer(&self.db, run, &history, metrics, continuation)
                .await?
        } else {
            IntentOutput::default()
        };
        let turn::Decision {
            output,
            assistant,
            continue_confirmed,
            resume_from,
        } = turn::interpret(
            &turn,
            candidate.map(|(_, plan)| plan),
            output,
            run.contract_version,
        );
        let turn::PreparedTurn {
            mut input,
            lexical,
            loss_request,
            history_choice,
            ..
        } = turn;
        match assistant {
            Some(AssistantIntent::AssistantIdentity) => {
                return Ok((
                    Plan::assistant_identity().into_direct_guidance(run.contract_version),
                    None,
                ));
            }
            Some(AssistantIntent::AccessScope) => {
                let scope = match self.tools.available_tools(credential, operation).await {
                    Ok(scope) => scope,
                    Err(Error::Unauthorized) => return Err(Error::Unauthorized),
                    Err(_) => AvailableTools {
                        incomplete: true,
                        ..Default::default()
                    },
                };
                return Ok((
                    Plan::available_queries(&scope.tools, scope.inventory_cost, scope.incomplete)
                        .into_direct_guidance(run.contract_version),
                    None,
                ));
            }
            Some(AssistantIntent::ClarifyScope) => {
                return Ok((
                    Plan::query_guidance(
                        "您想了解当前账号能查看哪些业务，还是想知道这份结果可以按哪些维度查看？",
                    ),
                    None,
                ));
            }
            Some(AssistantIntent::VerifyPrevious) => {
                let Some(amount) = output
                    .quoted_amount
                    .as_deref()
                    .and_then(|quote| business::normalize_quoted_amount(&input.text, quote))
                    .filter(|_| !input.start_new_task)
                else {
                    return Ok((
                        Plan::query_guidance("你想核对上一轮的哪个金额或哪项结果？"),
                        None,
                    ));
                };
                let revision = PlanRevision {
                    history: history.source_revision().await?,
                    policy: review.version(),
                    conflict: "HISTORY_CHANGED",
                };
                let message = history
                    .review_finance_amount(&amount, revision.history)
                    .await?;
                return Ok((
                    Plan::query_guidance(&message).into_direct_guidance(run.contract_version),
                    Some(revision),
                ));
            }
            _ => {}
        }
        if interpreting && output.intent.is_none() && !lexical.inventory_topic {
            let plan = if input.context.reference.is_some() {
                Plan::unclear_reference_question()
            } else {
                Plan::query_guidance("请说明您想查看的业务、结果或查询条件。")
            };
            return Ok((plan, None));
        }
        let dimensions = assistant == Some(AssistantIntent::ResultDimensions);
        input.resume_from_run_id = resume_from;
        let implicit_continuation = implicit_lookup && (continue_confirmed || dimensions);
        let previous = if implicit_continuation {
            candidate.map(|(turn, _)| turn)
        } else {
            None
        };
        let other_previous = if input.start_new_task || implicit_continuation {
            None
        } else {
            previous_turn(
                &self.db,
                run,
                supported,
                reply_to.is_some() || loss_request.is_some() || resume_from.is_some(),
                resume_from,
                continue_confirmed || dimensions,
                dimensions,
            )
            .await?
        };
        let previous = previous.or(other_previous.as_ref());
        let prior = previous.and_then(|turn| turn.visible_plan(&review));
        if dimensions {
            let visible_result = previous.is_some_and(|turn| {
                turn.answer.as_ref().is_some_and(|answer| {
                    !answer.evidence.is_empty()
                        && review.for_run(turn.id).masked_text(&answer.text).is_ok()
                })
            });
            let intent = prior
                .filter(|_| visible_result)
                .and_then(|plan| plan.intent);
            return Ok((
                Plan::result_dimensions(intent).into_direct_guidance(run.contract_version),
                None,
            ));
        }
        if continue_confirmed && resume_from.is_none() && prior.is_none() {
            return Ok((
                Plan::query_guidance("请先指定要继续的查询，或说明新的查询条件。"),
                None,
            ));
        }
        if implicit_continuation
            && continue_confirmed
            && let Some(turn) = previous
        {
            let visible = if let Some(answer) = turn.answer.as_ref() {
                history.query_scope_visible(turn.id, &answer.0).await?
            } else {
                false
            };
            if !visible {
                return Ok((
                    Plan::query_guidance("上一轮查询的范围当前不可用，请重新指定要查询的条件。"),
                    None,
                ));
            }
        }
        if resume_from.is_some()
            && (prior.is_none_or(|plan| {
                !plan.intent.is_some_and(Intent::inventory) || plan.window.is_none()
            }) || previous.is_none_or(|turn| {
                let content = review.for_run(turn.id);
                turn.answer.as_ref().is_none_or(|answer| {
                    content.masked_text(&answer.text).is_err()
                        || !answer.evidence.iter().any(|item| {
                            matches!(
                                item["tool"].as_str(),
                                Some(
                                    "inventory_period_summary"
                                        | "inventory_loss_ranking"
                                        | "inventory_evidence_page"
                                )
                            )
                        })
                })
            }))
        {
            return Err(Error::Conflict("HISTORY_REFERENCE_UNAVAILABLE"));
        }
        let open = previous
            .filter(|turn| turn.is_clarification)
            .and_then(|turn| {
                let answer = review
                    .for_run(turn.id)
                    .clarification(turn.answer.as_ref()?.0.clone())
                    .ok()?;
                (answer.coverage == "clarification").then_some(Clarification {
                    id: turn.id,
                    anchor: turn,
                    state: (prior?, answer),
                })
            });
        let binding = clarification::bind(reply_to.as_ref(), open)
            .map_err(|_| Error::Conflict("CLARIFICATION_CHANGED"))?;
        let prior = prior
            .filter(|_| binding.is_some() || previous.is_none_or(|turn| !turn.is_clarification));
        if run.contract_version >= db::HISTORY_RECALL_CONTRACT
            && let Some(bound) = &binding
            && !bound.state.0.history_offers.is_empty()
            && (reply_to.is_some() || history_choice.is_some())
        {
            return self
                .confirm_history(&history, input, supported, &review, bound)
                .await;
        }
        if run.contract_version >= db::HISTORY_RECALL_CONTRACT
            && resume_from.is_none()
            && reply_to.is_none()
            && history_choice.is_some()
        {
            return Err(Error::Conflict("CLARIFICATION_CHANGED"));
        }
        if let Some(request) = loss_request {
            let source = previous.zip(prior).and_then(|(turn, plan)| {
                if let Some(LossDetails::Choose { source, .. }) = &plan.loss_details {
                    binding.as_ref().map(|_| *source)
                } else if !turn.is_clarification {
                    Some(turn.id)
                } else {
                    None
                }
            });
            let mut reports = if let Some(source) = source {
                self.loss_reports(run, source, supported, &review).await?
            } else {
                vec![]
            };
            if let Some(bound) = &binding
                && let Some(LossDetails::Choose { choices, .. }) = &bound.state.0.loss_details
            {
                reports.retain(|item| {
                    choices.iter().any(|period| {
                        Some(period.snapshot) == item.snapshot
                            && Some(period.role) == item.period_role
                            && Some(&period.choice.window) == item.window.as_ref()
                            && bound.state.1.time_choices.contains(&period.choice)
                    })
                });
                if matches!(request, LossDetailRequest::Period(_))
                    && !reports.iter().any(|item| request.includes(item))
                {
                    return Err(Error::Conflict("CLARIFICATION_CHANGED"));
                }
            }
            let revision = previous.map(|turn| PlanRevision {
                history: turn.history_revision,
                policy: review.version(),
                conflict: if reply_to.is_some() {
                    "CLARIFICATION_CHANGED"
                } else {
                    "HISTORY_CHANGED"
                },
            });
            let filters = prior.map(|plan| plan.filters.clone()).unwrap_or_default();
            let mut plan = Plan::loss_details(&input, request, source, filters, reports);
            plan.based_on_run_id = resume_from;
            if task_versions && source.is_some() {
                plan.bind_task(
                    run.id,
                    previous.zip(prior).map(|(turn, plan)| (turn.id, plan)),
                );
            }
            return Ok((plan, revision));
        }
        let mut reply_anchor = None;
        let mut revision = resume_from.zip(previous).map(|(_, base)| PlanRevision {
            history: base.history_revision,
            policy: review.version(),
            conflict: "HISTORY_CHANGED",
        });
        if let Some(bound) = binding {
            let (prior, answer) = bound.state;
            let expected = || PlanRevision {
                history: bound.anchor.history_revision,
                policy: review.version(),
                conflict: "CLARIFICATION_CHANGED",
            };
            if run.contract_version >= db::CLARIFICATION_CONTRACT
                && let Some(mut resumed) = prior.resume_catalogue(&input, &answer.candidates)
            {
                if task_versions {
                    resumed.bind_task(run.id, Some((bound.id, prior)));
                }
                return Ok((resumed, Some(expected())));
            }
            if prior.answers_clarification(&input, &answer) {
                reply_anchor = Some(bound.anchor);
            }
            if reply_anchor.is_some() || reply_to.is_some() {
                revision = Some(expected());
            }
        }
        let preferred: Option<Value> = sqlx::query_scalar(
            "select value from agent_memory where org_id=$1 and issuer=$2
            and subject=$3 and client_id=$4 and key='default_warehouse' and value is not null",
        )
        .bind(run.org_id)
        .bind(&run.issuer)
        .bind(run.subject)
        .bind(credential.client.as_deref())
        .fetch_optional(&self.db)
        .await?;
        let warehouse = preferred
            .filter(|value| review.value(value).is_ok())
            .and_then(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()));
        if !interpreting
            && !continue_confirmed
            && reply_anchor.is_none()
            && reply_to.is_none()
            && input.context.reference.is_some()
            && lexical.intent.is_none()
        {
            return Ok((Plan::unclear_reference_question(), revision));
        }
        let calendar = if let Some(origin) = reply_anchor {
            calendar(
                origin.received_at,
                &origin.timezone,
                origin.week_start,
                origin.turn_seq,
                origin.calendar_revision,
                origin.previous_accounting_period.as_ref(),
            )?
        } else {
            calendar(
                run.received_at,
                &run.timezone,
                run.week_start,
                run.turn_seq,
                run.calendar_revision,
                run.previous_accounting_period.as_ref(),
            )?
        };
        let prior = prior.filter(|_| continue_confirmed || reply_anchor.is_some());
        let mut plan = turn::plan_business_query(
            run.contract_version,
            &input,
            prior,
            turn::BusinessIntent {
                output: &output,
                lexical,
                continue_confirmed,
            },
            calendar,
            warehouse,
            &credential.scopes,
        );
        plan.based_on_run_id = resume_from;
        if task_versions
            && (plan.uses_previous || resume_from.is_some())
            && let Some((base, matched)) = previous.zip(prior)
        {
            plan.bind_task(run.id, Some((base.id, matched)));
            revision.get_or_insert(PlanRevision {
                history: base.history_revision,
                policy: review.version(),
                conflict: "HISTORY_CHANGED",
            });
        }
        if run.contract_version >= db::PURCHASE_CANDIDATES_CONTRACT
            && resume_from.is_none()
            && !input.context.clears_scope()
        {
            plan.offer_purchase_candidates(&input, calendar);
        }
        if plan.catalogue_pair.is_some()
            && (run.contract_version < db::PAIRED_CATALOGUE_CONTRACT
                || plan.awaiting_inventory_metric
                    && run.contract_version < db::METRIC_SCOPE_CONTRACT)
        {
            plan.require_single_named_filter();
        }
        Ok((plan, revision))
    }
}

async fn previous_turn(
    db: &PgPool,
    run: &Run,
    supported: &[i16],
    include_unknown_contract: bool,
    selected: Option<Uuid>,
    business_only: bool,
    include_answer: bool,
) -> Result<Option<PreviousTurn>, Error> {
    Ok(sqlx::query_as::<_, PreviousTurn>(
        "select r.id,r.status='clarification' as is_clarification,
         r.received_at,r.turn_seq,r.timezone,r.week_start,r.calendar_revision,
         r.previous_accounting_period,c.history_revision,
         case when r.contract_version=any($3) then r.input end as input,
         case when r.contract_version=any($3) then r.plan end as plan,
         case when r.contract_version=any($3) and ($8::uuid is not null or $10 or r.status='clarification'
             and not exists (select 1 from agent_run later where later.conversation_id=r.conversation_id
             and later.turn_seq>r.turn_seq and later.turn_seq<$2 and later.status in ('completed','clarification')))
             then r.answer end as answer,
         case when $9 and $8::uuid is null then coalesce((
             select jsonb_agg(jsonb_build_object(
                 'start_new_task', coalesce(newer.input->'start_new_task'='true'::jsonb,false),
                 'text', newer.input->>'text'))
             from agent_run newer where newer.conversation_id=r.conversation_id
                 and newer.turn_seq>r.turn_seq and newer.turn_seq<$2
         ),'[]'::jsonb) else '[]'::jsonb end as newer_inputs
          from agent_run r join agent_conversation c on c.id=r.conversation_id
          where c.id=$1 and r.turn_seq<$2 and r.status in ('completed','clarification')
          and ($4 or (r.plan is not null and r.contract_version=any($3)))
          and ($8::uuid is null or (r.id=$8 and r.status='completed'))
          and (not $9 or (r.status='completed' and r.plan->>'intent' is not null))
          and c.org_id=$5 and c.issuer=$6 and c.subject=$7 and c.deleted_at is null
          order by r.turn_seq desc limit 1",
    )
    .bind(run.conversation_id)
    .bind(run.turn_seq)
    .bind(supported)
    .bind(include_unknown_contract)
    .bind(run.org_id)
    .bind(&run.issuer)
    .bind(run.subject)
    .bind(selected)
    .bind(business_only)
    .bind(include_answer)
    .fetch_optional(db)
    .await?
    .filter(|turn| !turn.newer_inputs.0.iter().any(TaskBoundary::starts_task)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn implicit_continuation_honors_stored_task_boundaries(db: PgPool) {
        let org = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query(
            "insert into agent_conversation(id,issuer,subject,org_id) values($1,'fixture',$2,$3)",
        )
        .bind(conversation)
        .bind(Uuid::new_v4())
        .bind(org)
        .execute(&db)
        .await
        .unwrap();
        let first = Uuid::new_v4();
        let boundary = Uuid::new_v4();
        let current = Uuid::new_v4();
        let plan = json!(Plan::empty(
            Some(Intent::Inventory),
            business::Filters::default()
        ));
        sqlx::query(
            "insert into agent_run(id,conversation_id,message_id,turn_seq,grant_id,credential_ref,
             request_hash,input,received_at,deadline,timezone,week_start,calendar_revision,contract_version,plan,status)
             select turns.id,$1,gen_random_uuid(),turns.seq,gen_random_uuid(),gen_random_uuid(),
                    'test',jsonb_build_object('text',turns.question),clock_timestamp(),
                    clock_timestamp()+interval '60 seconds','Asia/Shanghai',0,1,$2,turns.plan,turns.status
             from (values ($3::uuid,1,'上周库存',$6::jsonb,'completed'),
                          ($4,2,'请另查应收款',null,'clarification'),
                          ($5,3,'按仓库拆开',null,'queued')) as turns(id,seq,question,plan,status)",
        )
        .bind(conversation)
        .bind(db::CURRENT_CONTRACT)
        .bind(first)
        .bind(boundary)
        .bind(current)
        .bind(DbJson(plan))
        .execute(&db)
        .await
        .unwrap();
        let (run, _) = db::claim(&db).await.unwrap().unwrap();
        let supported = db::SUPPORTED_CONTRACTS;
        assert!(
            previous_turn(&db, &run, supported, false, None, true, true)
                .await
                .unwrap()
                .is_none()
        );
        let explicit = previous_turn(&db, &run, supported, false, Some(first), true, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(explicit.id, first);

        sqlx::query("update agent_run set input=$2 where id=$1")
            .bind(boundary)
            .bind(DbJson(json!({"text":"查商品「另查」的库存"})))
            .execute(&db)
            .await
            .unwrap();
        let implicit = previous_turn(&db, &run, supported, false, None, true, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(implicit.id, first);
    }
}
