use super::{BTreeSet, Intent, LazyLock, Plan, Regex, Uuid};

pub(super) static NAMED_FILTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?:商品|仓库)\s*[“「『"]([^”」』"\n]{1,100})[”」』"]|(?:只看|换成)\s*([\p{L}\p{N}_-]{1,32})\s*仓"#
).unwrap()
});

pub(super) static SPOKEN_INVENTORY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:请)?\s*(?:帮我|给我)?\s*(?:改看|改查|查询|查看|查一下|看一下|查查|看看|看下|查|看)?\s*",
        r"(?P<scope>[^，,。；;！!？?\n]{0,160}?)(?:期末库存|净报损|库存|在库|报损|损耗)",
        r"(?:\s*(?:和|与|及)\s*(?:期末库存|净报损|库存|报损|损耗))?",
        r"\s*(?:是?多少(?:件)?|情况|有多少(?:件)?|呢|怎么样|排行)?[。！!？?]?$"
    ))
    .unwrap()
});

pub(super) static SPOKEN_TOPIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:请)?\s*(?:帮我|给我)?\s*(?:查询|查看|查一下|看一下|查查|看看|看下|查|看)?\s*",
        r"(?P<scope>[^，,。；;！!？?\n]{1,160}?)\s*(?:的?情况(?:怎么样)?|怎么样)[。！!？?]?$"
    ))
    .unwrap()
});

static SPOKEN_PERIOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"上周[一二三四五六日天]?|[本这]周[一二三四五六日天]?|上个月|这个月|[上本]月|昨天|今天|[今去]年").unwrap()
});

static INVENTORY_METRIC_REPLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:查|看)?\s*(?:期末库存|库存|净报损|损耗|报损)",
        r"(?:\s*(?:和|与|及)\s*(?:期末库存|库存|净报损|损耗|报损))?",
        r"(?:[，,]\s*(?:件数|数量)(?:和|及)(?:金额|成本)(?:都要)?)?[。！!？?]?$"
    ))
    .unwrap()
});

pub(super) fn product_name<'a>(scope: &'a str, period: Option<&str>) -> Option<&'a str> {
    let scope = scope.trim().trim_end_matches('的').trim_end();
    let name = period
        .filter(|term| !term.is_empty())
        .map_or(scope, |term| {
            scope
                .strip_prefix(term)
                .or_else(|| scope.strip_suffix(term))
                .unwrap_or(scope)
        });
    let name = name.trim().trim_matches('的').trim();
    let generic = [
        "全部", "所有", "总", "整体", "全仓", "企业", "当前", "现在", "期末", "净", "累计",
    ];
    let query_words = [
        "对比",
        "比较",
        "再往前",
        "改查",
        "改看",
        "汇总",
        "请问",
        "商品",
        "仓库",
        "情况",
    ];
    (!name.is_empty()
        && name.chars().count() <= 100
        && !generic.contains(&name)
        && !query_words.iter().any(|term| name.contains(term))
        && name.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')' | '（' | '）')
        }))
    .then_some(name)
}

pub fn inventory_topic(text: &str) -> bool {
    let text = text.trim();
    if let Some(scope) = SPOKEN_TOPIC
        .captures(text)
        .and_then(|matched| matched.name("scope"))
    {
        let scope = scope.as_str().trim().trim_end_matches('的').trim_end();
        return NAMED_FILTER.is_match(scope)
            || SPOKEN_PERIOD.find(scope).is_some_and(|period| {
                let period = period.as_str();
                (scope.starts_with(period) || scope.ends_with(period))
                    && product_name(scope, Some(period)).is_some()
            });
    }
    if NAMED_FILTER.find_iter(text).take(2).count() != 2 {
        return false;
    }
    let remaining = NAMED_FILTER.replace_all(text, " ");
    let remaining = SPOKEN_PERIOD.replace_all(&remaining, " ");
    remaining
        .trim_matches(|c: char| c.is_whitespace() || "，,。！!？?的".contains(c))
        .is_empty()
}

pub fn continues_inventory_metric(text: &str, prior: Option<&Plan>) -> bool {
    prior.is_some_and(|previous| previous.awaiting_inventory_metric)
        && (INVENTORY_METRIC_REPLY.is_match(text.trim())
            || matches!(
                text.trim().trim_end_matches(['。', '！', '!', '？', '?']),
                "对" | "是" | "是的"
            ))
}

static UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}").unwrap()
});

pub(super) static PURCHASE_DOC_NO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"采购(?:订单|单)(?:号)?\s*[：:#]?\s*(?:[「“"]([^」”"\n]+)[」”"]|([A-Za-z0-9][A-Za-z0-9_.-]*))"#).unwrap()
});

static OWN_ACCOUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:我(?:的|本人|自己)?|本人)(?:的|目前|现在|当前|\s){0,8}(?:登录)?(?:账号|账户)")
        .unwrap()
});

pub(super) fn asks_stock_availability(text: &str) -> bool {
    ["可配量", "可配库存", "可用库存", "可供调动"]
        .iter()
        .any(|term| text.contains(term))
        || (text.contains("库存") || text.contains("预留") || text.contains("在库"))
            && ["可用量", "可配", "可用"]
                .iter()
                .any(|term| text.contains(term))
}

fn names_purchase(text: &str) -> bool {
    ["采购单", "采购订单", "采购款"]
        .iter()
        .any(|term| text.contains(term))
}

fn purchase_money_question(text: &str) -> bool {
    names_purchase(text)
        && [
            "应付",
            "返款",
            "付款",
            "付清",
            "付了",
            "实付",
            "已付款",
            "付过",
            "结清",
        ]
        .iter()
        .any(|term| text.contains(term))
}

pub(super) fn purchase_and_own_account(text: &str) -> bool {
    names_purchase(text)
        && OWN_ACCOUNT.is_match(text)
        && !text.contains("他人")
        && (purchase_money_question(text) || text.contains("收货"))
}

pub(crate) fn input_ids(text: &str) -> BTreeSet<Uuid> {
    UUID.find_iter(text)
        .filter_map(|id| Uuid::parse_str(id.as_str()).ok())
        .collect()
}

pub(crate) fn finance_status_change(text: &str) -> Option<bool> {
    if [
        "包含已核销",
        "包括已核销",
        "不限核销",
        "全部核销状态",
        "全部应收",
        "全部应付",
    ]
    .iter()
    .any(|term| text.contains(term))
    {
        Some(false)
    } else if ["未核销", "待核销", "未结清"]
        .iter()
        .any(|term| text.contains(term))
    {
        Some(true)
    } else {
        None
    }
}

pub fn classify(text: &str) -> Option<Intent> {
    use Intent::*;
    let text = NAMED_FILTER.replace_all(text, " ");
    let has = |words: &[&str]| words.iter().any(|term| text.contains(term));
    let stock = has(&["库存", "在库", "期末"]) || asks_stock_availability(&text);
    let loss = has(&["损耗", "报损"]);
    Some(if stock && loss {
        InventoryAndLoss
    } else if loss {
        Loss
    } else if stock {
        Inventory
    } else if purchase_and_own_account(&text) {
        if purchase_money_question(&text) {
            Funds
        } else {
            Purchase
        }
    } else if has(&["成员", "岗位", "权限"]) {
        Member
    } else if has(&["账号", "账户状态"]) {
        Account
    } else if purchase_money_question(&text) {
        Funds
    } else if has(&["应付", "采购欠款"]) && !has(&["付清", "付了", "实付"]) {
        Payables
    } else if has(&["应收", "客户欠款"]) && !has(&["收齐", "实收"]) {
        Receivables
    } else if has(&["账单", "对账差异"]) && has(&["渠道", "支付", "微信", "支付宝", "银联"])
    {
        Differences
    } else if (text.contains("采购") && has(&["结清", "已付款", "付过", "付款进度"]))
        || has(&[
            "付款", "支付", "付清", "收款", "退款", "资金", "实付", "实收",
        ])
    {
        Funds
    } else if has(&["核销", "反核销"]) {
        Allocation
    } else if has(&["采购", "收货"]) {
        Purchase
    } else if has(&["销售", "发货"]) {
        Sales
    } else if has(&["批次", "追溯", "召回"]) {
        Lot
    } else if has(&["对账", "差异"]) {
        Differences
    } else {
        return None;
    })
}

pub(crate) fn same_inventory_scope_query(text: &str) -> Option<&str> {
    ["同一仓库和商品", "同一个仓库和商品", "同一仓库、同一商品"]
        .iter()
        .find_map(|prefix| {
            text.trim()
                .strip_prefix(prefix)?
                .trim_start()
                .strip_prefix(['，', ','])
                .map(str::trim_start)
        })
}

pub fn is_followup(text: &str) -> bool {
    if matches!(
        text,
        "自然月" | "按自然月" | "企业账期" | "按企业账期" | "财务账期" | "按财务账期"
    ) {
        return true;
    }
    [
        "按已选范围继续",
        "只看",
        "改查",
        "改看",
        "截至",
        "刚才",
        "哪批",
        "哪一批",
        "今天",
        "本周",
        "上周",
        "本月",
        "上月",
        "往前",
        "再往前",
        "本期",
        "对照期",
        "继续",
        "呢",
        "报损单",
    ]
    .iter()
    .any(|word| text.starts_with(word) || text.ends_with(word))
}
