CREATE DOMAIN qty AS numeric(20,6) CHECK (VALUE <> 'NaN'::numeric);

CREATE DOMAIN unit_price AS numeric(20,8) CHECK (VALUE >= 0 AND VALUE <> 'NaN'::numeric);

-- 企业
CREATE TABLE organization (
    id uuid NOT NULL,
    name text NOT NULL,
    timezone text DEFAULT 'Asia/Shanghai' NOT NULL,
    PRIMARY KEY (id),
    CHECK (length(btrim(timezone)) > 0)
);

-- 进销存成员
CREATE TABLE member (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    cost_access boolean DEFAULT false NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, issuer, subject),
    CHECK (version > 0)
);

-- 成员岗位
CREATE TABLE member_role (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    role_code text NOT NULL,
    PRIMARY KEY (org_id, member_id, role_code),
    CHECK (role_code IN ('enterprise_admin', 'purchaser', 'salesperson', 'warehouse_operator', 'warehouse_supervisor', 'quality_inspector', 'quality_supervisor'))
);

-- 仓库档案
CREATE TABLE warehouse (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    code text NOT NULL,
    name text NOT NULL,
    timezone text NOT NULL,
    kind text NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    system_managed boolean DEFAULT false NOT NULL,
    archived_at timestamptz,
    archived_by uuid,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, code),
    CHECK (kind IN ('saleable', 'quarantine', 'transit')),
    CHECK (NOT system_managed OR kind = 'transit'),
    CHECK (archived_by IS NULL OR archived_at IS NOT NULL),
    CHECK (archived_at IS NULL OR (system_managed AND NOT enabled))
);

-- 成员仓库授权
CREATE TABLE warehouse_grant (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    PRIMARY KEY (org_id, member_id, warehouse_id)
);

-- 往来单位
CREATE TABLE partner (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    code text NOT NULL,
    name text NOT NULL,
    contact_ref text,
    is_supplier boolean DEFAULT false NOT NULL,
    is_customer boolean DEFAULT false NOT NULL,
    is_producer boolean DEFAULT false NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    min_delivery_days integer DEFAULT 0 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, code),
    CHECK (min_delivery_days >= 0),
    CHECK (is_supplier OR is_customer OR is_producer)
);

-- 商品档案
CREATE TABLE sku (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    code text NOT NULL,
    name text NOT NULL,
    specification text NOT NULL,
    base_unit_mode text GENERATED ALWAYS AS ('fixed'::text) STORED NOT NULL,
    base_unit_ratio qty GENERATED ALWAYS AS (1::qty) STORED NOT NULL,
    base_unit text NOT NULL,
    qty_scale smallint NOT NULL,
    tracking_mode text DEFAULT 'lot' NOT NULL,
    inspection_required boolean DEFAULT false NOT NULL,
    expiry_required boolean DEFAULT true NOT NULL,
    shelf_life_rule jsonb NOT NULL,
    rule_version integer NOT NULL,
    min_receipt_days integer NOT NULL,
    min_ship_days integer NOT NULL,
    warning_days integer NOT NULL,
    storage_requirements text,
    enabled boolean DEFAULT true NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, id, tracking_mode),
    UNIQUE (org_id, code),
    CHECK (qty_scale BETWEEN 0 AND 6),
    CHECK (tracking_mode IN ('quantity', 'lot', 'serial')),
    CHECK (NOT expiry_required OR tracking_mode = 'lot'),
    CHECK (tracking_mode <> 'serial' OR qty_scale = 0),
    CHECK (rule_version > 0),
    CHECK (min_receipt_days >= 0),
    CHECK (min_ship_days >= 0),
    CHECK (warning_days >= 0),
    CHECK (expiry_required OR (shelf_life_rule = '{}'::jsonb AND min_receipt_days = 0
        AND min_ship_days = 0 AND warning_days = 0))
);

-- 商品单位与换算
CREATE TABLE sku_unit (
    org_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    unit_code text NOT NULL,
    measure_mode text NOT NULL,
    base_per_unit qty,
    PRIMARY KEY (org_id, sku_id, unit_code),
    UNIQUE (org_id, sku_id, unit_code, measure_mode, base_per_unit),
    CHECK (measure_mode IN ('fixed', 'weighed')),
    CHECK ((measure_mode = 'fixed' AND base_per_unit IS NOT NULL AND base_per_unit > 0)
        OR (measure_mode = 'weighed' AND base_per_unit IS NULL))
);

-- 采购订单
CREATE TABLE purchase_order (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    doc_no text NOT NULL,
    partner_id uuid NOT NULL,
    partner_name text NOT NULL,
    business_date date NOT NULL,
    currency text DEFAULT 'CNY' NOT NULL,
    due_on date NOT NULL,
    status text NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    created_by uuid NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, doc_no),
    CHECK (currency = 'CNY'),
    CHECK (status IN ('draft', 'confirmed', 'closed', 'cancelled')),
    CHECK (version > 0)
);

-- 采购订单行
CREATE TABLE purchase_order_line (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    order_id uuid NOT NULL,
    line_no integer NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    sku_description text NOT NULL,
    unit_code text NOT NULL,
    unit_qty qty NOT NULL,
    base_per_unit qty,
    ordered qty NOT NULL,
    net_price_per_base unit_price NOT NULL,
    net_minor bigint NOT NULL,
    received qty DEFAULT 0 NOT NULL,
    closed qty DEFAULT 0 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, order_id, line_no),
    UNIQUE (org_id, id, warehouse_id, sku_id),
    CHECK (line_no > 0),
    CHECK (unit_qty > 0),
    CHECK (base_per_unit > 0),
    CHECK (ordered > 0),
    CHECK (net_minor >= 0),
    CHECK (received >= 0),
    CHECK (closed >= 0),
    CHECK (received + closed <= ordered)
);

-- 销售订单
CREATE TABLE sales_order (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    doc_no text NOT NULL,
    partner_id uuid NOT NULL,
    partner_name text NOT NULL,
    business_date date NOT NULL,
    currency text DEFAULT 'CNY' NOT NULL,
    due_on date NOT NULL,
    status text NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    created_by uuid NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, doc_no),
    CHECK (currency = 'CNY'),
    CHECK (status IN ('draft', 'confirmed', 'closed', 'cancelled')),
    CHECK (version > 0)
);

-- 销售订单行
CREATE TABLE sales_order_line (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    order_id uuid NOT NULL,
    line_no integer NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    sku_description text NOT NULL,
    unit_code text NOT NULL,
    unit_qty qty NOT NULL,
    base_per_unit qty,
    ordered qty NOT NULL,
    net_price_per_base unit_price NOT NULL,
    net_minor bigint NOT NULL,
    delivery_on date NOT NULL,
    min_remaining_days integer NOT NULL,
    shipped qty DEFAULT 0 NOT NULL,
    closed qty DEFAULT 0 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, order_id, line_no),
    UNIQUE (org_id, id, warehouse_id, sku_id),
    CHECK (line_no > 0),
    CHECK (unit_qty > 0),
    CHECK (base_per_unit > 0),
    CHECK (ordered > 0),
    CHECK (net_minor >= 0),
    CHECK (min_remaining_days >= 0),
    CHECK (shipped >= 0),
    CHECK (closed >= 0),
    CHECK (shipped + closed <= ordered)
);

-- 库存追踪标识
CREATE TABLE lot (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    sku_id uuid NOT NULL,
    internal_no text NOT NULL,
    tracking_mode text DEFAULT 'lot' NOT NULL,
    producer_id uuid,
    supplier_lot_no text,
    produced_on date,
    expires_on date,
    label_snapshot jsonb NOT NULL,
    date_rule_version integer,
    first_received_at timestamptz NOT NULL,
    date_locked_at timestamptz,
    recall_status text DEFAULT 'clear' NOT NULL,
    date_source text,
    verified_by uuid,
    verified_at timestamptz,
    version bigint DEFAULT 1 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, sku_id, internal_no),
    UNIQUE (org_id, id, sku_id),
    UNIQUE (org_id, id, sku_id, tracking_mode),
    CHECK (recall_status IN ('clear', 'blocked')),
    CHECK (tracking_mode = 'lot' OR (supplier_lot_no IS NULL AND produced_on IS NULL
        AND expires_on IS NULL)),
    CHECK (expires_on >= produced_on),
    CHECK ((verified_by IS NULL) = (verified_at IS NULL)),
    CHECK (date_source IS NULL OR (tracking_mode = 'lot' AND expires_on IS NOT NULL AND date_source IN ('gs1_ai17', 'gs1_ai15_derived', 'supplier_label', 'manual'))),
    CHECK (verified_at IS NULL OR (produced_on IS NOT NULL AND expires_on IS NOT NULL AND date_source IS NOT NULL AND date_rule_version IS NOT NULL AND date_rule_version > 0)),
    CHECK (date_locked_at IS NULL OR (verified_at IS NOT NULL AND date_locked_at >= verified_at)),
    CHECK (version > 0)
);

-- 库存并发控制行
CREATE TABLE stock_control (
    org_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    PRIMARY KEY (org_id, warehouse_id, sku_id)
);

-- 库存桶余额
CREATE TABLE stock_balance (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    quality text NOT NULL,
    on_hand qty DEFAULT 0 NOT NULL,
    reserved qty DEFAULT 0 NOT NULL,
    value bigint DEFAULT 0 NOT NULL,
    tracking_mode text DEFAULT 'lot' NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, warehouse_id, sku_id, lot_id, quality),
    UNIQUE (org_id, id, warehouse_id, sku_id, lot_id),
    UNIQUE (org_id, id, sku_id, lot_id),
    UNIQUE (org_id, id, warehouse_id, sku_id, lot_id, quality),
    CHECK (quality IN ('pending', 'qualified', 'quarantined')),
    CHECK (on_hand >= reserved AND reserved >= 0 AND value >= 0),
    CHECK (on_hand > 0 OR value = 0),
    CHECK (quality = 'qualified' OR reserved = 0),
    CHECK (tracking_mode <> 'serial' OR (on_hand IN (0, 1) AND reserved IN (0, 1)))
);

-- 仓储执行单
CREATE TABLE stock_doc (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    doc_no text NOT NULL,
    kind text NOT NULL,
    status text NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    business_date date NOT NULL,
    occurred_at timestamptz,
    created_by uuid NOT NULL,
    approved_by uuid,
    partner_id uuid,
    reason text,
    evidence_ref text,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, kind, doc_no),
    CHECK (kind IN ('opening', 'receipt', 'shipment', 'sales_return', 'purchase_return', 'loss',
        'other_issue', 'quality_change', 'transfer_dispatch', 'transfer_receive', 'transfer_back',
        'count_adjust', 'reversal')),
    CHECK (status IN ('draft', 'submitted', 'approved', 'posted', 'cancelled', 'completed_no_adjustment')),
    CHECK (status <> 'completed_no_adjustment' OR kind = 'count_adjust'),
    CHECK (occurred_at IS NULL OR nullif(btrim(evidence_ref), '') IS NOT NULL),
    CHECK (status NOT IN ('submitted', 'approved') OR kind IN ('opening', 'loss', 'count_adjust', 'reversal')),
    CHECK ((approved_by IS NOT NULL) = (kind IN ('opening', 'loss', 'count_adjust', 'reversal') AND status IN ('approved', 'posted'))),
    CHECK (version > 0),
    CHECK (kind NOT IN ('opening', 'loss', 'count_adjust', 'reversal') OR approved_by IS DISTINCT FROM created_by)
);

-- 仓储执行单审批历史
CREATE TABLE stock_doc_approval_history (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    doc_id uuid NOT NULL,
    doc_version bigint NOT NULL,
    action text NOT NULL,
    from_status text NOT NULL,
    to_status text NOT NULL,
    actor_id uuid NOT NULL,
    occurred_at timestamptz NOT NULL,
    reason text,
    PRIMARY KEY (org_id, id),
    CHECK (action IN ('submit', 'approve', 'reject', 'withdraw_approval', 'cancel')),
    CHECK (doc_version > 0),
    UNIQUE (org_id, doc_id, doc_version),
    CHECK (action NOT IN ('reject', 'withdraw_approval', 'cancel') OR nullif(btrim(reason), '') IS NOT NULL)
);

-- 仓储执行单行
CREATE TABLE stock_doc_line (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    doc_id uuid NOT NULL,
    line_no integer NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    base_qty qty NOT NULL,
    unit_code text NOT NULL,
    unit_qty qty NOT NULL,
    base_per_unit qty,
    sku_description text NOT NULL,
    loss_bucket_id uuid,
    reason text,
    loss_reason_code text,
    evidence_ref text,
    opening_import_key text,
    input_value_minor bigint,
    responsible_member_id uuid,
    tracking_mode text DEFAULT 'lot' NOT NULL,
    target_quality text,
    quality_reason text,
    source_bucket_id uuid,
    target_bucket_id uuid,
    opening_import_id uuid,
    opening_row_id uuid,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, doc_id, line_no),
    UNIQUE (org_id, doc_id, id),
    UNIQUE (org_id, id, sku_id, lot_id),
    UNIQUE (org_id, id, warehouse_id, sku_id, lot_id),
    UNIQUE (org_id, opening_import_key),
    UNIQUE (org_id, opening_row_id),
    CHECK ((opening_import_id IS NULL) = (opening_row_id IS NULL)),
    CHECK (line_no > 0),
    CHECK (base_qty > 0),
    CHECK (unit_qty > 0),
    CHECK (base_per_unit > 0),
    CHECK (input_value_minor >= 0),
    CHECK (loss_reason_code IS NULL OR loss_reason_code IN ('damaged','expired','count_shortage','transit_shortage','other')),
    CHECK (tracking_mode <> 'serial' OR (base_qty = 1)),
    CHECK (target_quality IS NULL OR target_quality IN ('pending', 'qualified', 'quarantined')),
    CHECK ((target_quality IS NULL) = (quality_reason IS NULL)),
    CHECK ((source_bucket_id IS NULL) = (target_bucket_id IS NULL) AND (source_bucket_id IS NULL OR source_bucket_id <> target_bucket_id))
);

-- 库存过账记录
CREATE TABLE posting (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    doc_id uuid NOT NULL,
    posted_at timestamptz NOT NULL,
    posted_by uuid NOT NULL,
    sealed_at timestamptz,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, doc_id),
    UNIQUE (org_id, id, doc_id)
);

-- 库存流水分录
CREATE TABLE stock_entry (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    posting_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    leg_no smallint NOT NULL,
    bucket_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    quality text NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    delta_qty qty NOT NULL,
    delta_value bigint NOT NULL,
    posted_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, posting_id, doc_line_id, leg_no),
    CHECK (leg_no > 0),
    CHECK (delta_qty <> 0),
    CHECK ((delta_qty > 0 AND delta_value >= 0) OR (delta_qty < 0 AND delta_value <= 0)),
    CHECK (quality IN ('pending', 'qualified', 'quarantined'))
);

-- 库存预留
CREATE TABLE reservation (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    sales_line_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    bucket_id uuid NOT NULL,
    allocated qty NOT NULL,
    released qty DEFAULT 0 NOT NULL,
    shipped qty DEFAULT 0 NOT NULL,
    state text DEFAULT 'active' NOT NULL,
    expires_at timestamptz NOT NULL,
    created_at timestamptz DEFAULT now() NOT NULL,
    released_at timestamptz,
    released_by uuid,
    released_reason text,
    version bigint DEFAULT 1 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, id, warehouse_id, sku_id, lot_id),
    CHECK (allocated > 0 AND version > 0),
    CHECK (released >= 0 AND shipped >= 0 AND released + shipped <= allocated),
    CHECK (state IN ('active', 'pending_realloc', 'released', 'consumed', 'expired')),
    CHECK ((state IN ('released', 'expired')) = (released_at IS NOT NULL)),
    CHECK ((state IN ('active', 'pending_realloc')) = (released + shipped < allocated)),
    CHECK (state NOT IN ('released', 'expired') OR nullif(btrim(released_reason), '') IS NOT NULL),
    CHECK (state <> 'released' OR released_by IS NOT NULL)
);

-- 库存预留事件
CREATE TABLE reservation_event (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    reservation_id uuid NOT NULL,
    kind text NOT NULL,
    quantity qty NOT NULL,
    posting_id uuid,
    reverses_id uuid,
    actor_ref text NOT NULL,
    reason text,
    occurred_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, reservation_id, id),
    UNIQUE (org_id, reverses_id),
    CHECK (kind IN ('allocate', 'release', 'ship', 'reverse', 'expire', 'realloc')),
    CHECK (quantity > 0),
    CHECK ((kind = 'reverse') = (reverses_id IS NOT NULL)),
    CHECK (kind <> 'ship' OR posting_id IS NOT NULL)
);

-- 采购收货来源
CREATE TABLE receipt_source (
    org_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    purchase_line_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    PRIMARY KEY (org_id, doc_line_id)
);

-- 销售发货来源
CREATE TABLE shipment_source (
    org_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    reservation_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    PRIMARY KEY (org_id, doc_line_id)
);

-- 退货来源
CREATE TABLE return_source (
    org_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    original_line_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    PRIMARY KEY (org_id, doc_line_id),
    UNIQUE (org_id, doc_line_id, original_line_id),
    CHECK (doc_line_id <> original_line_id)
);

-- 冲销来源
CREATE TABLE reversal_source (
    org_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    effective_posting_id uuid,
    original_line_id uuid NOT NULL,
    PRIMARY KEY (org_id, doc_line_id),
    CHECK (doc_line_id <> original_line_id)
);

-- 往来冲销的跨服务进度
CREATE TABLE reversal_request (
    org_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    request_id uuid NOT NULL,
    original_posting_id uuid NOT NULL,
    request_hash bytea NOT NULL,
    state text NOT NULL,
    hold_id uuid,
    PRIMARY KEY (org_id, doc_id),
    UNIQUE (org_id, request_id),
    UNIQUE (org_id, hold_id),
    UNIQUE (org_id, doc_id, hold_id),
    CHECK (state IN ('acquiring','held','cancelling','cancelled','posted','denied')),
    CHECK (state NOT IN ('held','posted') OR hold_id IS NOT NULL)
);

-- 收货异常
CREATE TABLE receipt_exception (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    purchase_line_id uuid NOT NULL,
    supplier_lot_no text,
    rejected_qty qty NOT NULL,
    reason text NOT NULL,
    evidence_ref text,
    recorded_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, id),
    CHECK (rejected_qty > 0)
);

-- 客户退件隔离收件
CREATE TABLE unidentified_return (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    custody_tag text NOT NULL,
    description text NOT NULL,
    unit_code text NOT NULL,
    quantity qty NOT NULL,
    evidence_ref text NOT NULL,
    received_by uuid NOT NULL,
    received_at timestamptz DEFAULT now() NOT NULL,
    claimed_line_id uuid,
    version bigint DEFAULT 1 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, custody_tag),
    UNIQUE (org_id, claimed_line_id),
    CHECK (quantity > 0 AND version > 0)
);

-- 质检记录
CREATE TABLE inspection (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    source_stock_line_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    inspector_id uuid NOT NULL,
    inspected_at timestamptz NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    status text DEFAULT 'draft' NOT NULL,
    reviewed_by uuid,
    reviewed_at timestamptz,
    reviewed_version bigint,
    result text NOT NULL,
    qualified_qty qty NOT NULL,
    quarantined_qty qty NOT NULL,
    measured_temp numeric(6,2),
    temperature_unit text,
    evidence_ref text,
    disposition_doc_id uuid,
    PRIMARY KEY (org_id, id),
    CHECK ((reviewed_by IS NULL) = (reviewed_at IS NULL) AND reviewed_by IS DISTINCT FROM inspector_id),
    CHECK ((reviewed_by IS NULL) = (reviewed_version IS NULL) AND (reviewed_version IS NULL OR reviewed_version BETWEEN 1 AND version)),
    UNIQUE (org_id, disposition_doc_id),
    UNIQUE (org_id, id, disposition_doc_id),
    CHECK (status IN ('draft','posted','reversed') AND version > 0),
    CHECK ((status = 'draft') = (disposition_doc_id IS NULL)),
    CHECK (qualified_qty >= 0),
    CHECK (quarantined_qty >= 0),
    CHECK (qualified_qty + quarantined_qty > 0),
    CHECK ((measured_temp IS NULL) = (temperature_unit IS NULL))
);

-- 质检结论对应的转桶明细
CREATE TABLE inspection_disposition (
    org_id uuid NOT NULL,
    inspection_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    outcome text NOT NULL,
    PRIMARY KEY (org_id, doc_line_id),
    UNIQUE (org_id, inspection_id, outcome),
    CHECK (outcome IN ('qualified','quarantined'))
);

-- 召回单
CREATE TABLE recall_case (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    case_no text NOT NULL,
    status text NOT NULL,
    reason text NOT NULL,
    created_by uuid NOT NULL,
    activated_at timestamptz,
    closed_at timestamptz,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, case_no),
    CHECK (status IN ('draft', 'active', 'closed'))
);

-- 召回批次
CREATE TABLE recall_lot (
    org_id uuid NOT NULL,
    case_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    released_at timestamptz,
    released_by uuid,
    PRIMARY KEY (org_id, case_id, lot_id),
    CHECK ((released_at IS NULL) = (released_by IS NULL))
);

-- 召回通知记录
CREATE TABLE recall_contact (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    case_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    shipment_line_id uuid NOT NULL,
    customer_id uuid NOT NULL,
    notified_at timestamptz,
    disposition text NOT NULL,
    evidence_ref text,
    recovered_qty qty DEFAULT 0 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, case_id, shipment_line_id),
    CHECK (recovered_qty >= 0)
);

-- 发货行的追回与销毁凭证
CREATE TABLE recall_disposition (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    shipment_line_id uuid NOT NULL,
    kind text NOT NULL,
    quantity qty NOT NULL,
    return_line_id uuid,
    evidence_line_key text NOT NULL,
    evidence_ref text NOT NULL,
    recorded_by uuid NOT NULL,
    recorded_at timestamptz DEFAULT now() NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, evidence_line_key),
    UNIQUE (org_id, return_line_id),
    CHECK (quantity > 0 AND kind IN ('returned','destroyed')),
    CHECK ((kind = 'returned') = (return_line_id IS NOT NULL))
);

-- 仓间调拨行
CREATE TABLE transfer_line (
    org_id uuid NOT NULL,
    dispatch_line_id uuid NOT NULL,
    transit_warehouse_id uuid NOT NULL,
    source_warehouse_id uuid NOT NULL,
    destination_warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    dispatched qty NOT NULL,
    received qty DEFAULT 0 NOT NULL,
    sent_back qty DEFAULT 0 NOT NULL,
    lost qty DEFAULT 0 NOT NULL,
    PRIMARY KEY (org_id, dispatch_line_id),
    UNIQUE (org_id, transit_warehouse_id),
    UNIQUE (org_id, dispatch_line_id, sku_id, lot_id),
    CHECK (dispatched > 0),
    CHECK (source_warehouse_id <> destination_warehouse_id
        AND transit_warehouse_id <> source_warehouse_id
        AND transit_warehouse_id <> destination_warehouse_id),
    CHECK (received >= 0 AND sent_back >= 0 AND lost >= 0
        AND received + sent_back + lost <= dispatched)
);

-- 调拨出入库关联
CREATE TABLE transfer_leg (
    org_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    dispatch_line_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    action text NOT NULL,
    PRIMARY KEY (org_id, doc_line_id),
    CHECK (action IN ('receive', 'send_back', 'loss'))
);

-- 盘点范围与冻结状态
CREATE TABLE count_scope (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    count_doc_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    state text DEFAULT 'draft' NOT NULL,
    created_by uuid NOT NULL,
    frozen_at timestamptz,
    frozen_by uuid,
    released_at timestamptz,
    released_by uuid,
    released_reason text,
    version bigint DEFAULT 1 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, id, warehouse_id, sku_id),
    UNIQUE (org_id, count_doc_id, warehouse_id, sku_id),
    CHECK (state IN ('draft', 'frozen', 'released', 'cancelled')),
    CHECK (version > 0),
    CHECK ((frozen_by IS NULL) = (frozen_at IS NULL)),
    CHECK ((released_by IS NULL) = (released_at IS NULL)),
    CHECK (state <> 'frozen' OR frozen_by IS NOT NULL),
    CHECK ((state IN ('released', 'cancelled')) = (released_by IS NOT NULL)),
    CHECK (state <> 'released' OR frozen_by IS NOT NULL),
    CHECK (state NOT IN ('released', 'cancelled') OR nullif(btrim(released_reason), '') IS NOT NULL)
);

-- 盘点结果
CREATE TABLE count_result (
    org_id uuid NOT NULL,
    scope_id uuid NOT NULL,
    bucket_id uuid NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    book_qty qty NOT NULL,
    actual_qty qty,
    counted_by uuid,
    counted_at timestamptz,
    adjustment_line_id uuid,
    version bigint DEFAULT 1 NOT NULL,
    PRIMARY KEY (org_id, scope_id, bucket_id),
    CHECK (book_qty >= 0),
    CHECK (actual_qty >= 0),
    CHECK (version > 0),
    CHECK ((actual_qty IS NULL) = (counted_by IS NULL)),
    CHECK ((counted_by IS NULL) = (counted_at IS NULL))
);

-- 交易过账与财务回执
CREATE TABLE trade_posting (
    org_id uuid NOT NULL,
    posting_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    partner_id uuid NOT NULL,
    trade_type text NOT NULL,
    currency text NOT NULL,
    due_on date NOT NULL,
    aggregate_version bigint DEFAULT 1 NOT NULL,
    supersedes_posting_id uuid,
    finance_status text DEFAULT 'pending' NOT NULL,
    finance_hold_id uuid,
    finance_reply_event_id uuid,
    finance_reply_version bigint,
    current_event_id uuid NOT NULL,
    finance_error text,
    PRIMARY KEY (org_id, posting_id),
    UNIQUE (org_id, posting_id, doc_id),
    CHECK (trade_type IN ('receipt', 'shipment', 'sales_return', 'purchase_return', 'reversal')),
    CHECK (currency = 'CNY'),
    CHECK (finance_status IN ('pending', 'booked', 'needs_review')),
    CHECK (trade_type <> 'reversal' OR finance_hold_id IS NOT NULL),
    CHECK (aggregate_version > 0),
    CHECK (supersedes_posting_id IS NULL OR supersedes_posting_id <> posting_id),
    CHECK (finance_reply_version IS NULL OR finance_reply_version > 0),
    CHECK (coalesce(finance_reply_version, 0) = aggregate_version - CASE WHEN finance_status = 'pending' THEN 1 ELSE 0 END),
    CHECK ((finance_status = 'pending') = (finance_reply_event_id IS NULL)),
    CHECK (finance_status <> 'needs_review' OR finance_error IS NOT NULL)
);

-- 交易金额快照行
CREATE TABLE trade_line (
    org_id uuid NOT NULL,
    doc_line_id uuid NOT NULL,
    posting_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    purchase_line_id uuid,
    sales_line_id uuid,
    original_line_id uuid,
    base_qty qty NOT NULL,
    net_price_per_base unit_price NOT NULL,
    amount_minor bigint NOT NULL,
    cost_minor bigint NOT NULL,
    finance_entry_id uuid,
    PRIMARY KEY (org_id, doc_line_id),
    CHECK (base_qty > 0),
    CHECK (amount_minor >= 0),
    CHECK (cost_minor >= 0),
    CHECK (num_nonnulls(purchase_line_id, sales_line_id) = 1),
    CHECK (doc_line_id IS DISTINCT FROM original_line_id)
);

-- 进销存命令幂等回执
CREATE TABLE command_result (
    org_id uuid NOT NULL,
    actor_ref text NOT NULL,
    command_type text NOT NULL,
    idem_key text NOT NULL,
    resource_id uuid NOT NULL,
    request_hash bytea NOT NULL,
    response_status integer,
    response_body jsonb,
    created_at timestamptz DEFAULT now() NOT NULL,
    receipt_pruned_at timestamptz,
    PRIMARY KEY (org_id, actor_ref, command_type, idem_key),
    CHECK ((response_status IS NULL) = (response_body IS NULL))
);

-- 进销存审计事件
CREATE TABLE audit_event (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    actor_ref text NOT NULL,
    actor_issuer text,
    actor_subject text,
    action text NOT NULL,
    resource_type text NOT NULL,
    resource_id uuid NOT NULL,
    before_summary jsonb,
    after_summary jsonb,
    result text DEFAULT 'succeeded' NOT NULL,
    request_id text NOT NULL,
    correlation_id text,
    reason text,
    source_ip inet,
    source_device text,
    occurred_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, occurred_at, id),
    CHECK (result IN ('succeeded', 'failed')),
    CHECK ((actor_issuer IS NULL) = (actor_subject IS NULL))
) PARTITION BY RANGE (occurred_at);

-- 业务事件发件箱
CREATE TABLE outbox (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    destination text NOT NULL,
    event_type text NOT NULL,
    aggregate_id uuid NOT NULL,
    aggregate_version bigint NOT NULL,
    occurred_at timestamptz NOT NULL,
    correlation_id text NOT NULL,
    payload jsonb,
    envelope_hash bytea NOT NULL,
    archive_ref text,
    archived_at timestamptz,
    next_attempt_at timestamptz DEFAULT now() NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    lease_id uuid,
    lease_until timestamptz,
    delivered_at timestamptz,
    dead_at timestamptz,
    PRIMARY KEY (org_id, event_id),
    UNIQUE (event_id),
    UNIQUE (org_id, destination, aggregate_id, aggregate_version),
    UNIQUE (org_id, aggregate_id, aggregate_version, event_id),
    CHECK (aggregate_version > 0),
    CHECK (delivered_at IS NULL OR dead_at IS NULL),
    CHECK ((lease_id IS NULL) = (lease_until IS NULL)),
    CHECK ((payload IS NULL) = (archived_at IS NOT NULL) AND (archived_at IS NOT NULL) = (archive_ref IS NOT NULL)),
    CHECK (archived_at IS NULL OR delivered_at IS NOT NULL)
);

-- 业务事件收件箱
CREATE TABLE consumer_inbox (
    org_id uuid NOT NULL,
    producer text NOT NULL,
    event_id uuid NOT NULL,
    event_type text NOT NULL,
    aggregate_id uuid NOT NULL,
    aggregate_version bigint NOT NULL,
    occurred_at timestamptz NOT NULL,
    correlation_id text NOT NULL,
    payload jsonb,
    envelope_hash bytea NOT NULL,
    archive_ref text,
    archived_at timestamptz,
    received_at timestamptz DEFAULT now() NOT NULL,
    status text DEFAULT 'pending' NOT NULL,
    next_attempt_at timestamptz DEFAULT now() NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    lease_id uuid,
    lease_until timestamptz,
    processed_at timestamptz,
    applied_at timestamptz,
    dead_at timestamptz,
    dead_reason text,
    last_error text,
    PRIMARY KEY (org_id, producer, event_id),
    UNIQUE (producer, event_id),
    UNIQUE (producer, org_id, aggregate_id, aggregate_version),
    CHECK (status IN ('pending', 'applied', 'rejected', 'dead')),
    CHECK (attempts >= 0),
    CHECK (aggregate_version > 0),
    CHECK ((lease_id IS NULL) = (lease_until IS NULL)),
    CHECK ((status = 'applied') = (applied_at IS NOT NULL)),
    CHECK (status IN ('applied', 'rejected', 'dead') OR processed_at IS NULL),
    CHECK (status NOT IN ('applied', 'rejected', 'dead') OR processed_at IS NOT NULL),
    CHECK ((status = 'dead') = (dead_at IS NOT NULL AND nullif(btrim(dead_reason), '') IS NOT NULL)),
    CHECK (status = 'pending' OR lease_id IS NULL),
    CHECK ((payload IS NULL) = (archived_at IS NOT NULL) AND (archived_at IS NOT NULL) = (archive_ref IS NOT NULL)),
    CHECK (archived_at IS NULL OR status IN ('applied', 'rejected'))
);

-- 入站事件聚合进度
CREATE TABLE consumer_inbox_progress (
    producer text NOT NULL,
    org_id uuid NOT NULL,
    aggregate_id uuid NOT NULL,
    applied_version bigint DEFAULT 0 NOT NULL,
    updated_at timestamptz DEFAULT now() NOT NULL,
    PRIMARY KEY (producer, org_id, aggregate_id),
    CHECK (applied_version >= 0)
);

-- 入站事件冲突凭据
CREATE TABLE inbox_conflict (
    producer text NOT NULL,
    event_id uuid NOT NULL,
    incoming_event_id uuid NOT NULL,
    envelope_hash bytea NOT NULL,
    evidence_ref text NOT NULL,
    received_at timestamptz DEFAULT now() NOT NULL,
    PRIMARY KEY (producer, event_id, envelope_hash)
);

-- 期初库存导入批次
CREATE TABLE opening_import (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL,
    status text NOT NULL,
    source_ref text NOT NULL,
    source_hash bytea NOT NULL,
    total_rows integer DEFAULT 0 NOT NULL,
    error_rows integer DEFAULT 0 NOT NULL,
    total_minor bigint,
    requested_by uuid NOT NULL,
    approved_by uuid,
    created_at timestamptz DEFAULT now() NOT NULL,
    approved_at timestamptz,
    posted_at timestamptz,
    reversed_at timestamptz,
    stock_doc_id uuid,
    posting_id uuid,
    reversal_ref uuid,
    version bigint DEFAULT 1 NOT NULL,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, stock_doc_id),
    UNIQUE (org_id, id, stock_doc_id),
    UNIQUE (org_id, posting_id),
    CHECK (kind = 'stock'),
    CHECK (status IN ('draft','validating','validated','approved','posted','reversed','failed','cancelled')),
    CHECK (total_rows >= 0),
    CHECK (error_rows >= 0),
    CHECK (total_minor >= 0),
    CHECK (version > 0),
    CHECK ((status IN ('posted','reversed')) = (posting_id IS NOT NULL)),
    CHECK ((stock_doc_id IS NOT NULL) = (posting_id IS NOT NULL)),
    CHECK (reversal_ref IS NULL OR reversal_ref <> posting_id),
    CHECK (approved_by IS NULL OR approved_by <> requested_by),
    CHECK (status NOT IN ('approved','posted','reversed') OR approved_by IS NOT NULL),
    CHECK (status NOT IN ('posted','reversed') OR posted_at IS NOT NULL),
    CHECK ((status = 'reversed') = (reversal_ref IS NOT NULL AND reversed_at IS NOT NULL)),
    CHECK (version > 0)
);

-- 期初库存导入行
CREATE TABLE opening_import_row (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    import_id uuid NOT NULL,
    row_no integer NOT NULL,
    payload jsonb NOT NULL,
    status text NOT NULL,
    error_code text,
    error_detail text,
    version bigint DEFAULT 1 NOT NULL,
    updated_at timestamptz DEFAULT now() NOT NULL,
    PRIMARY KEY (org_id, import_id, row_no),
    UNIQUE (org_id, id),
    UNIQUE (org_id, import_id, id),
    CHECK (row_no > 0),
    CHECK (status IN ('pending','valid','invalid','posted')),
    CHECK (version > 0),
    CHECK (status <> 'invalid' OR error_code IS NOT NULL)
);

-- Outbox 死信
CREATE TABLE outbox_dead_letter (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    destination text NOT NULL,
    event_type text NOT NULL,
    payload jsonb NOT NULL,
    error_code text,
    error_detail text,
    attempts integer NOT NULL,
    first_failed_at timestamptz NOT NULL,
    last_failed_at timestamptz NOT NULL,
    status text NOT NULL,
    replayed_at timestamptz,
    replayed_by text,
    discard_reason text,
    PRIMARY KEY (org_id, event_id, destination),
    CHECK (attempts > 0),
    CHECK (status IN ('pending','replayed','discarded')),
    CHECK (last_failed_at >= first_failed_at),
    CHECK (status <> 'replayed' OR replayed_at IS NOT NULL),
    CHECK (status <> 'discarded' OR discard_reason IS NOT NULL)
);

-- 库存日结
CREATE TABLE inventory_daily_balance (
    org_id uuid NOT NULL,
    business_date date NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    quality text NOT NULL,
    on_hand qty NOT NULL,
    value bigint NOT NULL,
    watermark_at timestamptz,
    entry_watermark uuid,
    computed_at timestamptz NOT NULL,
    PRIMARY KEY (org_id, business_date, warehouse_id, sku_id, lot_id, quality)
) PARTITION BY RANGE (business_date);

-- 库存日结待重算标记
CREATE TABLE report_dirty (
    org_id uuid NOT NULL,
    business_date date NOT NULL,
    warehouse_id uuid NOT NULL,
    sku_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    quality text NOT NULL,
    version bigint DEFAULT 1 NOT NULL,
    marked_at timestamptz DEFAULT now() NOT NULL,
    PRIMARY KEY (org_id, warehouse_id, sku_id, lot_id, quality, business_date),
    CHECK (version > 0)
);

-- 报表快照
CREATE TABLE report_snapshot (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL,
    params jsonb NOT NULL,
    snapshot_at timestamptz NOT NULL,
    watermark text,
    status text NOT NULL,
    error_code text,
    row_count integer DEFAULT 0 NOT NULL,
    expires_at timestamptz NOT NULL,
    created_by text NOT NULL,
    created_at timestamptz DEFAULT now() NOT NULL,
    PRIMARY KEY (org_id, id),
    CHECK (status IN ('building','ready','expired','failed')),
    CHECK (row_count >= 0),
    CHECK (expires_at > snapshot_at)
);

-- 报表快照明细
CREATE TABLE report_snapshot_row (
    org_id uuid NOT NULL,
    snapshot_id uuid NOT NULL,
    row_no integer NOT NULL,
    data jsonb NOT NULL,
    field_tags jsonb DEFAULT '{}'::jsonb NOT NULL,
    PRIMARY KEY (org_id, snapshot_id, row_no),
    CHECK (row_no > 0)
);

-- 业务告警
CREATE TABLE alert (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL,
    severity text NOT NULL,
    subject_type text NOT NULL,
    subject_id uuid,
    dedup_key text NOT NULL,
    business_date date NOT NULL,
    status text NOT NULL,
    first_seen_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    occurrences integer DEFAULT 1 NOT NULL,
    payload jsonb DEFAULT '{}'::jsonb NOT NULL,
    acked_by text,
    acked_at timestamptz,
    resolved_by text,
    resolved_at timestamptz,
    resolution text,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, dedup_key, business_date),
    CHECK (severity IN ('info','warning','critical')),
    CHECK (status IN ('open','acked','resolved')),
    CHECK (occurrences > 0),
    CHECK (last_seen_at >= first_seen_at),
    CHECK (status <> 'acked' OR acked_at IS NOT NULL),
    CHECK (status <> 'resolved' OR resolved_at IS NOT NULL)
);

-- 告警投递
CREATE TABLE alert_delivery (
    org_id uuid NOT NULL,
    alert_id uuid NOT NULL,
    channel text NOT NULL,
    target_ref text NOT NULL,
    status text NOT NULL,
    attempts integer DEFAULT 0 NOT NULL,
    last_error text,
    created_at timestamptz DEFAULT now() NOT NULL,
    sent_at timestamptz,
    PRIMARY KEY (org_id, alert_id, channel, target_ref),
    CHECK (channel IN ('in_app','email','webhook')),
    CHECK (status IN ('pending','sent','failed')),
    CHECK (attempts >= 0),
    CHECK (status <> 'sent' OR sent_at IS NOT NULL)
);

-- 周期任务调度
CREATE TABLE job_schedule (
    org_id uuid NOT NULL,
    job_name text NOT NULL,
    next_run_at timestamptz NOT NULL,
    lease_id uuid,
    lease_until timestamptz,
    last_started_at timestamptz,
    last_finished_at timestamptz,
    last_status text,
    last_error text,
    PRIMARY KEY (org_id, job_name),
    CHECK (last_status IN ('succeeded','failed','skipped'))
);

-- Cross-table references follow table definitions to allow cyclic dependencies.
ALTER TABLE member ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE member_role ADD FOREIGN KEY (org_id, member_id)
    REFERENCES member(org_id, id);
ALTER TABLE warehouse ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE warehouse_grant ADD FOREIGN KEY (org_id, member_id)
    REFERENCES member(org_id, id);
ALTER TABLE warehouse_grant ADD FOREIGN KEY (org_id, warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE partner ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE sku ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE sku ADD FOREIGN KEY (org_id, id, base_unit, base_unit_mode, base_unit_ratio)
    REFERENCES sku_unit(org_id, sku_id, unit_code, measure_mode, base_per_unit) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE sku_unit ADD FOREIGN KEY (org_id, sku_id)
    REFERENCES sku(org_id, id);
ALTER TABLE purchase_order ADD FOREIGN KEY (org_id, partner_id)
    REFERENCES partner(org_id, id);
ALTER TABLE purchase_order ADD FOREIGN KEY (org_id, created_by)
    REFERENCES member(org_id, id);
ALTER TABLE purchase_order_line ADD FOREIGN KEY (org_id, order_id)
    REFERENCES purchase_order(org_id, id);
ALTER TABLE purchase_order_line ADD FOREIGN KEY (org_id, warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE purchase_order_line ADD FOREIGN KEY (org_id, sku_id, unit_code)
    REFERENCES sku_unit(org_id, sku_id, unit_code);
ALTER TABLE sales_order ADD FOREIGN KEY (org_id, partner_id)
    REFERENCES partner(org_id, id);
ALTER TABLE sales_order ADD FOREIGN KEY (org_id, created_by)
    REFERENCES member(org_id, id);
ALTER TABLE sales_order_line ADD FOREIGN KEY (org_id, order_id)
    REFERENCES sales_order(org_id, id);
ALTER TABLE sales_order_line ADD FOREIGN KEY (org_id, warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE sales_order_line ADD FOREIGN KEY (org_id, sku_id, unit_code)
    REFERENCES sku_unit(org_id, sku_id, unit_code);
ALTER TABLE lot ADD FOREIGN KEY (org_id, sku_id)
    REFERENCES sku(org_id, id);
ALTER TABLE lot ADD FOREIGN KEY (org_id, sku_id, tracking_mode)
    REFERENCES sku(org_id, id, tracking_mode);
ALTER TABLE lot ADD FOREIGN KEY (org_id, producer_id)
    REFERENCES partner(org_id, id);
ALTER TABLE lot ADD FOREIGN KEY (org_id, verified_by)
    REFERENCES member(org_id, id);
ALTER TABLE stock_control ADD FOREIGN KEY (org_id, warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE stock_control ADD FOREIGN KEY (org_id, sku_id)
    REFERENCES sku(org_id, id);
ALTER TABLE stock_balance ADD FOREIGN KEY (org_id, warehouse_id, sku_id)
    REFERENCES stock_control(org_id, warehouse_id, sku_id);
ALTER TABLE stock_balance ADD FOREIGN KEY (org_id, lot_id, sku_id, tracking_mode)
    REFERENCES lot(org_id, id, sku_id, tracking_mode);
ALTER TABLE stock_doc ADD FOREIGN KEY (org_id, created_by)
    REFERENCES member(org_id, id);
ALTER TABLE stock_doc ADD FOREIGN KEY (org_id, approved_by)
    REFERENCES member(org_id, id);
ALTER TABLE stock_doc ADD FOREIGN KEY (org_id, partner_id)
    REFERENCES partner(org_id, id);
ALTER TABLE stock_doc_approval_history ADD FOREIGN KEY (org_id, doc_id)
    REFERENCES stock_doc(org_id, id);
ALTER TABLE stock_doc_approval_history ADD FOREIGN KEY (org_id, actor_id)
    REFERENCES member(org_id, id);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, opening_import_id, opening_row_id)
    REFERENCES opening_import_row(org_id, import_id, id);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, opening_import_id, doc_id)
    REFERENCES opening_import(org_id, id, stock_doc_id) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, responsible_member_id)
    REFERENCES member(org_id, id);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, doc_id)
    REFERENCES stock_doc(org_id, id);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, lot_id, sku_id, tracking_mode)
    REFERENCES lot(org_id, id, sku_id, tracking_mode);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, sku_id, unit_code)
    REFERENCES sku_unit(org_id, sku_id, unit_code);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, loss_bucket_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_balance(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, source_bucket_id, sku_id, lot_id)
    REFERENCES stock_balance(org_id, id, sku_id, lot_id);
ALTER TABLE stock_doc_line ADD FOREIGN KEY (org_id, target_bucket_id, sku_id, lot_id)
    REFERENCES stock_balance(org_id, id, sku_id, lot_id);
ALTER TABLE posting ADD FOREIGN KEY (org_id, doc_id)
    REFERENCES stock_doc(org_id, id);
ALTER TABLE posting ADD FOREIGN KEY (org_id, posted_by)
    REFERENCES member(org_id, id);
ALTER TABLE stock_entry ADD FOREIGN KEY (org_id, posting_id, doc_id)
    REFERENCES posting(org_id, id, doc_id);
ALTER TABLE stock_entry ADD FOREIGN KEY (org_id, doc_id, doc_line_id)
    REFERENCES stock_doc_line(org_id, doc_id, id);
ALTER TABLE stock_entry ADD FOREIGN KEY (org_id, doc_line_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, sku_id, lot_id);
ALTER TABLE stock_entry ADD FOREIGN KEY (org_id, bucket_id, warehouse_id, sku_id, lot_id, quality)
    REFERENCES stock_balance(org_id, id, warehouse_id, sku_id, lot_id, quality);
ALTER TABLE reservation ADD FOREIGN KEY (org_id, sales_line_id, warehouse_id, sku_id)
    REFERENCES sales_order_line(org_id, id, warehouse_id, sku_id);
ALTER TABLE reservation ADD FOREIGN KEY (org_id, bucket_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_balance(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE reservation ADD FOREIGN KEY (org_id, released_by)
    REFERENCES member(org_id, id);
ALTER TABLE reservation_event ADD FOREIGN KEY (org_id, reservation_id)
    REFERENCES reservation(org_id, id);
ALTER TABLE reservation_event ADD FOREIGN KEY (org_id, posting_id)
    REFERENCES posting(org_id, id);
ALTER TABLE reservation_event ADD FOREIGN KEY (org_id, reservation_id, reverses_id)
    REFERENCES reservation_event(org_id, reservation_id, id);
ALTER TABLE receipt_source ADD FOREIGN KEY (org_id, doc_line_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE receipt_source ADD FOREIGN KEY (org_id, purchase_line_id, warehouse_id, sku_id)
    REFERENCES purchase_order_line(org_id, id, warehouse_id, sku_id);
ALTER TABLE shipment_source ADD FOREIGN KEY (org_id, doc_line_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE shipment_source ADD FOREIGN KEY (org_id, reservation_id, warehouse_id, sku_id, lot_id)
    REFERENCES reservation(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE return_source ADD FOREIGN KEY (org_id, doc_line_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE return_source ADD FOREIGN KEY (org_id, original_line_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE reversal_source ADD FOREIGN KEY (org_id, doc_line_id)
    REFERENCES stock_doc_line(org_id, id);
ALTER TABLE reversal_source ADD FOREIGN KEY (org_id, original_line_id)
    REFERENCES stock_doc_line(org_id, id);
ALTER TABLE reversal_source ADD FOREIGN KEY (org_id, doc_id, doc_line_id)
    REFERENCES stock_doc_line(org_id, doc_id, id);
ALTER TABLE reversal_source ADD FOREIGN KEY (org_id, effective_posting_id, doc_id)
    REFERENCES posting(org_id, id, doc_id);
ALTER TABLE reversal_request ADD FOREIGN KEY (org_id, doc_id)
    REFERENCES stock_doc(org_id, id);
ALTER TABLE reversal_request ADD FOREIGN KEY (org_id, original_posting_id)
    REFERENCES posting(org_id, id);
ALTER TABLE receipt_exception ADD FOREIGN KEY (org_id, purchase_line_id)
    REFERENCES purchase_order_line(org_id, id);
ALTER TABLE unidentified_return ADD FOREIGN KEY (org_id, warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE unidentified_return ADD FOREIGN KEY (org_id, received_by)
    REFERENCES member(org_id, id);
ALTER TABLE unidentified_return ADD FOREIGN KEY (org_id, claimed_line_id)
    REFERENCES return_source(org_id, doc_line_id);
ALTER TABLE inspection ADD FOREIGN KEY (org_id, source_stock_line_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, sku_id, lot_id);
ALTER TABLE inspection ADD FOREIGN KEY (org_id, inspector_id)
    REFERENCES member(org_id, id);
ALTER TABLE inspection ADD FOREIGN KEY (org_id, reviewed_by)
    REFERENCES member(org_id, id);
ALTER TABLE inspection ADD FOREIGN KEY (org_id, disposition_doc_id)
    REFERENCES stock_doc(org_id, id);
ALTER TABLE inspection_disposition ADD FOREIGN KEY (org_id, inspection_id, doc_id)
    REFERENCES inspection(org_id, id, disposition_doc_id);
ALTER TABLE inspection_disposition ADD FOREIGN KEY (org_id, doc_id, doc_line_id)
    REFERENCES stock_doc_line(org_id, doc_id, id);
ALTER TABLE recall_case ADD FOREIGN KEY (org_id, created_by)
    REFERENCES member(org_id, id);
ALTER TABLE recall_lot ADD FOREIGN KEY (org_id, case_id)
    REFERENCES recall_case(org_id, id);
ALTER TABLE recall_lot ADD FOREIGN KEY (org_id, lot_id)
    REFERENCES lot(org_id, id);
ALTER TABLE recall_lot ADD FOREIGN KEY (org_id, released_by)
    REFERENCES member(org_id, id);
ALTER TABLE recall_contact ADD FOREIGN KEY (org_id, case_id, lot_id)
    REFERENCES recall_lot(org_id, case_id, lot_id);
ALTER TABLE recall_contact ADD FOREIGN KEY (org_id, shipment_line_id)
    REFERENCES shipment_source(org_id, doc_line_id);
ALTER TABLE recall_contact ADD FOREIGN KEY (org_id, shipment_line_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, sku_id, lot_id);
ALTER TABLE recall_contact ADD FOREIGN KEY (org_id, customer_id)
    REFERENCES partner(org_id, id);
ALTER TABLE recall_disposition ADD FOREIGN KEY (org_id, shipment_line_id)
    REFERENCES shipment_source(org_id, doc_line_id);
ALTER TABLE recall_disposition ADD FOREIGN KEY (org_id, return_line_id, shipment_line_id)
    REFERENCES return_source(org_id, doc_line_id, original_line_id);
ALTER TABLE recall_disposition ADD FOREIGN KEY (org_id, recorded_by)
    REFERENCES member(org_id, id);
ALTER TABLE transfer_line ADD FOREIGN KEY (org_id, dispatch_line_id, source_warehouse_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE transfer_line ADD FOREIGN KEY (org_id, transit_warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE transfer_line ADD FOREIGN KEY (org_id, destination_warehouse_id)
    REFERENCES warehouse(org_id, id);
ALTER TABLE transfer_leg ADD FOREIGN KEY (org_id, doc_line_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, sku_id, lot_id);
ALTER TABLE transfer_leg ADD FOREIGN KEY (org_id, dispatch_line_id, sku_id, lot_id)
    REFERENCES transfer_line(org_id, dispatch_line_id, sku_id, lot_id);
ALTER TABLE count_scope ADD FOREIGN KEY (org_id, count_doc_id)
    REFERENCES stock_doc(org_id, id);
ALTER TABLE count_scope ADD FOREIGN KEY (org_id, warehouse_id, sku_id)
    REFERENCES stock_control(org_id, warehouse_id, sku_id);
ALTER TABLE count_scope ADD FOREIGN KEY (org_id, created_by)
    REFERENCES member(org_id, id);
ALTER TABLE count_scope ADD FOREIGN KEY (org_id, frozen_by)
    REFERENCES member(org_id, id);
ALTER TABLE count_scope ADD FOREIGN KEY (org_id, released_by)
    REFERENCES member(org_id, id);
ALTER TABLE count_result ADD FOREIGN KEY (org_id, scope_id, warehouse_id, sku_id)
    REFERENCES count_scope(org_id, id, warehouse_id, sku_id);
ALTER TABLE count_result ADD FOREIGN KEY (org_id, bucket_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_balance(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE count_result ADD FOREIGN KEY (org_id, adjustment_line_id, warehouse_id, sku_id, lot_id)
    REFERENCES stock_doc_line(org_id, id, warehouse_id, sku_id, lot_id);
ALTER TABLE count_result ADD FOREIGN KEY (org_id, counted_by)
    REFERENCES member(org_id, id);
ALTER TABLE trade_posting ADD FOREIGN KEY (org_id, posting_id, doc_id)
    REFERENCES posting(org_id, id, doc_id);
ALTER TABLE trade_posting ADD FOREIGN KEY (org_id, partner_id)
    REFERENCES partner(org_id, id);
ALTER TABLE trade_posting ADD FOREIGN KEY (org_id, doc_id, finance_hold_id)
    REFERENCES reversal_request(org_id, doc_id, hold_id);
ALTER TABLE trade_posting ADD FOREIGN KEY (org_id, supersedes_posting_id)
    REFERENCES trade_posting(org_id, posting_id);
ALTER TABLE trade_posting ADD FOREIGN KEY (org_id, posting_id, aggregate_version, current_event_id)
    REFERENCES outbox(org_id, aggregate_id, aggregate_version, event_id) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE trade_line ADD FOREIGN KEY (org_id, posting_id, doc_id)
    REFERENCES trade_posting(org_id, posting_id, doc_id);
ALTER TABLE trade_line ADD FOREIGN KEY (org_id, doc_id, doc_line_id)
    REFERENCES stock_doc_line(org_id, doc_id, id);
ALTER TABLE trade_line ADD FOREIGN KEY (org_id, purchase_line_id)
    REFERENCES purchase_order_line(org_id, id);
ALTER TABLE trade_line ADD FOREIGN KEY (org_id, sales_line_id)
    REFERENCES sales_order_line(org_id, id);
ALTER TABLE trade_line ADD FOREIGN KEY (org_id, original_line_id)
    REFERENCES trade_line(org_id, doc_line_id);
ALTER TABLE command_result ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE audit_event ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE outbox ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE consumer_inbox ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE consumer_inbox_progress ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE inbox_conflict ADD FOREIGN KEY (producer, event_id)
    REFERENCES consumer_inbox(producer, event_id);
ALTER TABLE opening_import ADD FOREIGN KEY (org_id)
    REFERENCES organization(id);
ALTER TABLE opening_import ADD FOREIGN KEY (org_id, stock_doc_id)
    REFERENCES stock_doc(org_id, id);
ALTER TABLE opening_import ADD FOREIGN KEY (org_id, posting_id, stock_doc_id)
    REFERENCES posting(org_id, id, doc_id);
ALTER TABLE opening_import ADD FOREIGN KEY (org_id, reversal_ref)
    REFERENCES posting(org_id, id);
ALTER TABLE opening_import ADD FOREIGN KEY (org_id, requested_by)
    REFERENCES member(org_id, id);
ALTER TABLE opening_import ADD FOREIGN KEY (org_id, approved_by)
    REFERENCES member(org_id, id);
ALTER TABLE opening_import_row ADD FOREIGN KEY (org_id, import_id)
    REFERENCES opening_import;
ALTER TABLE report_snapshot_row ADD FOREIGN KEY (org_id, snapshot_id)
    REFERENCES report_snapshot;
ALTER TABLE alert_delivery ADD FOREIGN KEY (org_id, alert_id)
    REFERENCES alert;

CREATE INDEX member_identity ON member (issuer, subject);
CREATE INDEX warehouse_catalog ON warehouse (org_id, kind, system_managed, id);
CREATE INDEX po_list ON purchase_order (org_id, status, id);
CREATE INDEX po_partner ON purchase_order (org_id, partner_id, id);
CREATE INDEX po_date ON purchase_order (org_id, business_date, id);
CREATE INDEX so_list ON sales_order (org_id, status, id);
CREATE INDEX so_partner ON sales_order (org_id, partner_id, id);
CREATE INDEX so_date ON sales_order (org_id, business_date, id);
CREATE UNIQUE INDEX one_quantity_identity ON lot (org_id, sku_id)
    WHERE tracking_mode = 'quantity';
CREATE INDEX lot_fefo ON lot (org_id, sku_id, expires_on, first_received_at, id)
    WHERE recall_status = 'clear' AND expires_on IS NOT NULL;
CREATE INDEX lot_expiry ON lot (org_id, expires_on, id)
    WHERE expires_on IS NOT NULL;
CREATE INDEX lot_fifo ON lot (org_id, sku_id, first_received_at, id)
    WHERE recall_status = 'clear' AND expires_on IS NULL;
CREATE UNIQUE INDEX serial_one_location ON stock_balance (org_id, lot_id)
    WHERE tracking_mode = 'serial' AND on_hand > 0;
CREATE INDEX balance_by_lot ON stock_balance (org_id, lot_id, warehouse_id);
CREATE INDEX balance_by_sku ON stock_balance (org_id, sku_id, id);
CREATE INDEX doc_list ON stock_doc (org_id, status, id);
CREATE INDEX doc_kind_list ON stock_doc (org_id, kind, status, id);
CREATE INDEX doc_business_date ON stock_doc (org_id, business_date, id);
CREATE INDEX doc_approval_history ON stock_doc_approval_history (org_id, doc_id, occurred_at, id);
CREATE INDEX doc_line_lot ON stock_doc_line (org_id, lot_id, doc_id);
CREATE INDEX doc_line_warehouse ON stock_doc_line (org_id, warehouse_id, doc_id);
CREATE INDEX entry_bucket_time ON stock_entry (org_id, bucket_id, posted_at, id);
CREATE INDEX entry_lot_time ON stock_entry (org_id, lot_id, posted_at, id);
CREATE INDEX entry_time ON stock_entry (org_id, posted_at, id);
CREATE INDEX entry_sku_time ON stock_entry (org_id, sku_id, posted_at, id);
CREATE INDEX entry_warehouse_time ON stock_entry (org_id, warehouse_id, posted_at, id);
CREATE UNIQUE INDEX reservation_active ON reservation (org_id, sales_line_id, bucket_id)
    WHERE state IN ('active', 'pending_realloc');
CREATE INDEX reservation_order ON reservation (org_id, sales_line_id, id);
CREATE INDEX reservation_bucket ON reservation (org_id, bucket_id, id)
    WHERE state IN ('active', 'pending_realloc');
CREATE INDEX reservation_expiry ON reservation (org_id, expires_at, id)
    WHERE state IN ('active', 'pending_realloc');
CREATE INDEX receipt_order ON receipt_source (org_id, purchase_line_id);
CREATE INDEX shipment_reservation ON shipment_source (org_id, reservation_id);
CREATE INDEX returns_original ON return_source (org_id, original_line_id);
CREATE UNIQUE INDEX reversal_once ON reversal_source (org_id, original_line_id)
    WHERE effective_posting_id IS NOT NULL;
CREATE INDEX reversal_original ON reversal_source (org_id, original_line_id);
CREATE INDEX reversal_recovery ON reversal_request (org_id, state, doc_id)
    WHERE state IN ('acquiring','cancelling');
CREATE INDEX inspection_source ON inspection (org_id, source_stock_line_id);
CREATE INDEX recall_by_lot ON recall_lot (org_id, lot_id)
    WHERE released_at IS NULL;
CREATE INDEX transfer_leg_origin ON transfer_leg (org_id, dispatch_line_id);
CREATE UNIQUE INDEX count_one_freeze ON count_scope (org_id, warehouse_id, sku_id)
    WHERE state = 'frozen';
CREATE INDEX trade_pending ON trade_posting (org_id, finance_status, posting_id)
    WHERE finance_status IN ('pending', 'needs_review');
CREATE UNIQUE INDEX trade_supersedes ON trade_posting (org_id, supersedes_posting_id)
    WHERE supersedes_posting_id IS NOT NULL;
CREATE INDEX trade_by_posting ON trade_line (org_id, posting_id);
CREATE INDEX trade_by_original ON trade_line (org_id, original_line_id)
    WHERE original_line_id IS NOT NULL;
CREATE INDEX command_result_age ON command_result (org_id, created_at);
CREATE INDEX audit_by_resource ON audit_event (org_id, resource_type, resource_id, occurred_at);
CREATE INDEX audit_by_actor ON audit_event (org_id, actor_issuer, actor_subject, occurred_at, id);
CREATE INDEX audit_by_workload ON audit_event (org_id, actor_ref, occurred_at, id)
    WHERE actor_subject IS NULL;
CREATE INDEX outbox_due ON outbox (next_attempt_at, event_id)
    WHERE delivered_at IS NULL AND dead_at IS NULL;
CREATE INDEX inbox_due ON consumer_inbox (org_id, status, next_attempt_at, event_id)
    WHERE status = 'pending';
CREATE INDEX inbox_lease ON consumer_inbox (lease_until)
    WHERE status = 'pending' AND lease_id IS NOT NULL;
CREATE UNIQUE INDEX opening_source_hash_active ON opening_import (org_id, kind, source_hash)
    WHERE status NOT IN ('failed','cancelled','reversed');
CREATE UNIQUE INDEX opening_one_posted ON opening_import (org_id, kind)
    WHERE status = 'posted';
CREATE INDEX dead_letter_pending ON outbox_dead_letter (last_failed_at, event_id)
    WHERE status = 'pending';
CREATE INDEX report_dirty_due ON report_dirty (org_id, warehouse_id, business_date);
CREATE INDEX alert_resolved_age ON alert (org_id, resolved_at, id)
    WHERE status='resolved';
CREATE INDEX job_due ON job_schedule (next_run_at);

-- Run under the migration/partition maintenance role. Audit boundaries are UTC.
CREATE FUNCTION ensure_psi_partitions(month_start date) RETURNS void
LANGUAGE plpgsql SET timezone = 'UTC' AS $$
DECLARE
    first_day date := date_trunc('month', month_start)::date;
    next_month date := (first_day + interval '1 month')::date;
    suffix text := to_char(first_day, 'YYYY_MM');
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('psi_monthly_partitions', 0));
    EXECUTE format('CREATE TABLE IF NOT EXISTS %I PARTITION OF audit_event FOR VALUES FROM (%L) TO (%L)',
                   'audit_event_' || suffix, first_day, next_month);
    EXECUTE format('CREATE TABLE IF NOT EXISTS %I PARTITION OF inventory_daily_balance FOR VALUES FROM (%L) TO (%L)',
                   'inventory_daily_balance_' || suffix, first_day, next_month);
END
$$;

REVOKE ALL ON FUNCTION ensure_psi_partitions(date) FROM PUBLIC;
SELECT ensure_psi_partitions((now() AT TIME ZONE 'UTC')::date);
SELECT ensure_psi_partitions(((now() AT TIME ZONE 'UTC') + interval '1 month')::date);

CREATE FUNCTION psi_reject_history_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'Historical rows in % are append-only', TG_TABLE_NAME USING ERRCODE = '23514';
END
$$;

CREATE TRIGGER stock_entry_append_only BEFORE UPDATE OR DELETE ON stock_entry
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER approval_history_append_only BEFORE UPDATE OR DELETE ON stock_doc_approval_history
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER reservation_event_append_only BEFORE UPDATE OR DELETE ON reservation_event
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER audit_event_append_only BEFORE UPDATE OR DELETE ON audit_event
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

CREATE FUNCTION protect_lot_dates() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.date_locked_at IS NOT NULL AND
       ROW(OLD.date_locked_at, OLD.produced_on, OLD.expires_on, OLD.date_source, OLD.date_rule_version,
           OLD.verified_at, OLD.verified_by, OLD.label_snapshot)
       IS DISTINCT FROM
       ROW(NEW.date_locked_at, NEW.produced_on, NEW.expires_on, NEW.date_source, NEW.date_rule_version,
           NEW.verified_at, NEW.verified_by, NEW.label_snapshot)
    THEN
        RAISE EXCEPTION 'Released lot dates and evidence are immutable' USING ERRCODE = '23514';
    END IF;
    IF ROW(OLD.produced_on, OLD.expires_on, OLD.date_source, OLD.date_rule_version, OLD.label_snapshot)
        IS DISTINCT FROM ROW(NEW.produced_on, NEW.expires_on, NEW.date_source, NEW.date_rule_version, NEW.label_snapshot)
    THEN
        IF NEW.version <= OLD.version THEN
            RAISE EXCEPTION 'Editing lot dates requires a new version' USING ERRCODE = '23514';
        END IF;
        IF NEW.verified_at IS NOT DISTINCT FROM OLD.verified_at THEN
            NEW.verified_at := NULL;
            NEW.verified_by := NULL;
        END IF;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER lot_dates_immutable_after_release BEFORE UPDATE ON lot
    FOR EACH ROW EXECUTE FUNCTION protect_lot_dates();

-- A posting stays open only inside its creating transaction.
CREATE FUNCTION require_open_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    head posting%ROWTYPE;
BEGIN
    SELECT * INTO STRICT head FROM posting
    WHERE org_id = NEW.org_id AND id = NEW.posting_id FOR UPDATE;
    IF head.sealed_at IS NOT NULL OR NEW.posted_at <> head.posted_at THEN
        RAISE EXCEPTION 'Cannot append a ledger leg outside its open posting' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER stock_entry_open_head BEFORE INSERT ON stock_entry
    FOR EACH ROW EXECUTE FUNCTION require_open_posting();

CREATE FUNCTION immutable_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR OLD.sealed_at IS NOT NULL OR
       (to_jsonb(NEW) - 'sealed_at') <> (to_jsonb(OLD) - 'sealed_at') THEN
        RAISE EXCEPTION 'Posting history is immutable' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER posting_history BEFORE UPDATE OR DELETE ON posting
    FOR EACH ROW EXECUTE FUNCTION immutable_posting();

CREATE FUNCTION check_posting_at_commit() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    head posting%ROWTYPE;
    doc stock_doc%ROWTYPE;
BEGIN
    SELECT * INTO STRICT head FROM posting WHERE org_id = NEW.org_id AND id = NEW.id;
    SELECT * INTO STRICT doc FROM stock_doc WHERE org_id = head.org_id AND id = head.doc_id;
    IF head.sealed_at IS NULL OR head.sealed_at < head.posted_at OR doc.status <> 'posted' THEN
        RAISE EXCEPTION 'Posting must be sealed with its document' USING ERRCODE = '23514';
    END IF;
    IF doc.kind <> 'receipt' THEN RETURN NULL; END IF;
    IF NOT EXISTS (SELECT FROM stock_doc_line WHERE org_id = doc.org_id AND doc_id = doc.id)
       OR EXISTS (
           SELECT FROM stock_doc_line l
           LEFT JOIN receipt_source r ON (r.org_id, r.doc_line_id) = (l.org_id, l.id)
           LEFT JOIN trade_line t ON (t.org_id, t.doc_line_id) = (l.org_id, l.id)
           LEFT JOIN stock_entry e ON (e.org_id, e.doc_line_id, e.posting_id) = (l.org_id, l.id, head.id)
           WHERE l.org_id = doc.org_id AND l.doc_id = doc.id
             AND (r.doc_line_id IS NULL OR t.posting_id IS DISTINCT FROM head.id
                  OR t.purchase_line_id IS DISTINCT FROM r.purchase_line_id OR t.base_qty <> l.base_qty
                  OR e.id IS NULL OR e.leg_no <> 1 OR e.warehouse_id <> l.warehouse_id
                  OR e.quality IS DISTINCT FROM l.target_quality OR e.delta_qty <> l.base_qty
                  OR e.delta_value <> t.cost_minor)
       ) THEN
        RAISE EXCEPTION 'Receipt lines, stock legs and trade snapshots must reconcile' USING ERRCODE = '23514';
    END IF;
    RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER posting_check_on_commit AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_posting_at_commit();

CREATE FUNCTION guard_stock_line() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    org uuid;
    doc uuid;
    state text;
BEGIN
    IF TG_OP = 'UPDATE' AND (NEW.org_id, NEW.id, NEW.doc_id) IS DISTINCT FROM (OLD.org_id, OLD.id, OLD.doc_id) THEN
        RAISE EXCEPTION 'Stock document line identity is immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN org := OLD.org_id; doc := OLD.doc_id;
    ELSE org := NEW.org_id; doc := NEW.doc_id; END IF;
    SELECT status INTO STRICT state FROM stock_doc WHERE org_id = org AND id = doc FOR UPDATE;
    IF state = 'posted' THEN
        RAISE EXCEPTION 'Posted document lines are immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER stock_line_history BEFORE INSERT OR UPDATE OR DELETE ON stock_doc_line
    FOR EACH ROW EXECUTE FUNCTION guard_stock_line();

CREATE TRIGGER finalized_stock_doc BEFORE UPDATE OR DELETE ON stock_doc
    FOR EACH ROW WHEN (OLD.status = 'posted') EXECUTE FUNCTION psi_reject_history_change();

CREATE FUNCTION guard_receipt_source() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    source_org uuid;
    line uuid;
    state text;
BEGIN
    IF TG_OP = 'UPDATE' AND (NEW.org_id, NEW.doc_line_id) IS DISTINCT FROM (OLD.org_id, OLD.doc_line_id) THEN
        RAISE EXCEPTION 'Receipt source identity is immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN source_org := OLD.org_id; line := OLD.doc_line_id;
    ELSE source_org := NEW.org_id; line := NEW.doc_line_id; END IF;
    SELECT d.status INTO STRICT state FROM stock_doc d JOIN stock_doc_line l ON (l.org_id, l.doc_id) = (d.org_id, d.id)
    WHERE l.org_id = source_org AND l.id = line FOR UPDATE OF d;
    IF state = 'posted' THEN
        RAISE EXCEPTION 'Posted receipt source is immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER receipt_source_history BEFORE INSERT OR UPDATE OR DELETE ON receipt_source
    FOR EACH ROW EXECUTE FUNCTION guard_receipt_source();

-- Retain the first observed delivery failure when retrying under a new lease.
ALTER TABLE outbox ADD COLUMN first_failed_at timestamptz;

-- Store only routing metadata for a conflicting delivery; the incoming body may contain business data.
ALTER TABLE inbox_conflict ADD COLUMN envelope_summary jsonb;

-- Approval binds the verified dates as well as the inspection version.
ALTER TABLE inspection ADD COLUMN reviewed_dates_at timestamptz,
    ADD CHECK (reviewed_dates_at IS NULL OR reviewed_by IS NOT NULL);

CREATE FUNCTION guard_inspection_edit() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF ROW(NEW.org_id,NEW.id,NEW.source_stock_line_id,NEW.sku_id,NEW.lot_id,NEW.inspector_id)
       IS DISTINCT FROM ROW(OLD.org_id,OLD.id,OLD.source_stock_line_id,OLD.sku_id,OLD.lot_id,OLD.inspector_id) THEN
        RAISE EXCEPTION 'Inspection source and inspector are immutable' USING ERRCODE='23514';
    END IF;
    IF ROW(NEW.inspected_at,NEW.result,NEW.qualified_qty,NEW.quarantined_qty,NEW.measured_temp,NEW.temperature_unit,NEW.evidence_ref)
       IS DISTINCT FROM ROW(OLD.inspected_at,OLD.result,OLD.qualified_qty,OLD.quarantined_qty,OLD.measured_temp,OLD.temperature_unit,OLD.evidence_ref) THEN
        IF OLD.status <> 'draft' OR NEW.status <> 'draft' OR NEW.version <> OLD.version+1 THEN
            RAISE EXCEPTION 'Editing a conclusion requires a new draft version' USING ERRCODE='23514';
        END IF;
        NEW.reviewed_by := NULL;
        NEW.reviewed_at := NULL;
        NEW.reviewed_version := NULL;
        NEW.reviewed_dates_at := NULL;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER inspection_evidence BEFORE UPDATE ON inspection
    FOR EACH ROW EXECUTE FUNCTION guard_inspection_edit();

CREATE FUNCTION check_inspection_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    conclusion inspection%ROWTYPE;
BEGIN
    IF NOT EXISTS (SELECT FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id AND kind='quality_change') THEN
        RETURN NULL;
    END IF;
    SELECT * INTO STRICT conclusion FROM inspection WHERE org_id=NEW.org_id AND disposition_doc_id=NEW.doc_id;
    IF conclusion.status <> 'posted'
       OR (SELECT count(*) FROM stock_doc_line WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id)
            <> (conclusion.qualified_qty>0)::int+(conclusion.quarantined_qty>0)::int
       OR EXISTS (
            SELECT FROM stock_doc_line l
            JOIN stock_doc_line src ON src.org_id=l.org_id AND src.id=conclusion.source_stock_line_id
            LEFT JOIN inspection_disposition d ON (d.org_id,d.doc_line_id)=(l.org_id,l.id)
            LEFT JOIN stock_entry neg ON (neg.org_id,neg.posting_id,neg.doc_line_id,neg.leg_no)=(l.org_id,NEW.id,l.id,1)
            LEFT JOIN stock_entry pos ON (pos.org_id,pos.posting_id,pos.doc_line_id,pos.leg_no)=(l.org_id,NEW.id,l.id,2)
            WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id AND (
                d.inspection_id IS DISTINCT FROM conclusion.id OR d.outcome IS DISTINCT FROM l.target_quality
                OR (src.warehouse_id,src.sku_id,src.lot_id) IS DISTINCT FROM (l.warehouse_id,l.sku_id,l.lot_id)
                OR l.base_qty <> CASE d.outcome WHEN 'qualified' THEN conclusion.qualified_qty ELSE conclusion.quarantined_qty END
                OR neg.bucket_id IS DISTINCT FROM l.source_bucket_id OR pos.bucket_id IS DISTINCT FROM l.target_bucket_id
                OR neg.id IS NULL OR pos.id IS NULL OR neg.quality <> 'pending' OR pos.quality <> d.outcome
                OR neg.delta_qty <> -l.base_qty OR pos.delta_qty <> l.base_qty OR neg.delta_value <> -pos.delta_value
            )
       ) OR EXISTS (SELECT FROM stock_entry WHERE org_id=NEW.org_id AND posting_id=NEW.id AND leg_no>2) THEN
        RAISE EXCEPTION 'Inspection dispositions and ledger legs must reconcile' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER inspection_posting_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_inspection_posting();
CREATE TRIGGER inspection_disposition_history BEFORE UPDATE OR DELETE ON inspection_disposition
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

-- Fine-grained implementation and archive permissions have no implicit business role.
CREATE TABLE member_capability (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    capability text NOT NULL CHECK (capability IN ('catalog.manage','opening.import','opening.approve','opening.post','opening.read')),
    PRIMARY KEY (org_id,member_id,capability),
    FOREIGN KEY (org_id,member_id) REFERENCES member(org_id,id)
);

ALTER TABLE opening_import ADD COLUMN business_date date, ADD COLUMN validation_error text;
UPDATE opening_import i SET business_date=coalesce(
    (SELECT d.business_date FROM stock_doc d WHERE d.org_id=i.org_id AND d.id=i.stock_doc_id),
    (i.created_at AT TIME ZONE o.timezone)::date)
FROM organization o WHERE o.id=i.org_id;
ALTER TABLE opening_import ALTER COLUMN business_date SET NOT NULL;
ALTER TABLE opening_import_row ADD COLUMN validated_facts jsonb;

CREATE FUNCTION guard_opening_row() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE batch_state text;
BEGIN
    IF TG_OP='DELETE' THEN
        RAISE EXCEPTION 'Opening source evidence is immutable' USING ERRCODE='23514';
    END IF;
    SELECT status INTO STRICT batch_state FROM opening_import
        WHERE org_id=NEW.org_id AND id=NEW.import_id FOR SHARE;
    IF TG_OP='INSERT' THEN
        IF batch_state='draft' AND NEW.status='pending' THEN RETURN NEW; END IF;
    ELSIF (OLD.org_id,OLD.id,OLD.import_id,OLD.row_no,OLD.payload) IS NOT DISTINCT FROM
          (NEW.org_id,NEW.id,NEW.import_id,NEW.row_no,NEW.payload) AND NEW.version=OLD.version+1 THEN
        IF batch_state='validating' AND OLD.status='pending' AND NEW.status IN ('valid','invalid') THEN RETURN NEW; END IF;
        IF batch_state='approved' AND OLD.status='valid' AND NEW.status='posted'
           AND OLD.validated_facts IS NOT DISTINCT FROM NEW.validated_facts THEN RETURN NEW; END IF;
    END IF;
    RAISE EXCEPTION 'Invalid opening row transition' USING ERRCODE='23514';
END
$$;
CREATE TRIGGER opening_row_history BEFORE INSERT OR UPDATE OR DELETE ON opening_import_row
    FOR EACH ROW EXECUTE FUNCTION guard_opening_row();

CREATE FUNCTION check_opening_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE batch opening_import%ROWTYPE;
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id AND kind='opening') THEN RETURN NULL; END IF;
    SELECT * INTO STRICT batch FROM opening_import WHERE org_id=NEW.org_id AND stock_doc_id=NEW.doc_id AND posting_id=NEW.id;
    IF batch.status <> 'posted' OR batch.total_rows=0 OR batch.error_rows<>0
       OR (SELECT count(*) FROM opening_import_row WHERE org_id=batch.org_id AND import_id=batch.id)<>batch.total_rows
       OR (SELECT count(*) FROM stock_doc_line WHERE org_id=batch.org_id AND doc_id=NEW.doc_id)<>batch.total_rows
       OR (SELECT sum(delta_value) FROM stock_entry WHERE org_id=batch.org_id AND posting_id=NEW.id) IS DISTINCT FROM batch.total_minor::numeric
       OR NOT EXISTS (SELECT FROM stock_doc d WHERE d.org_id=batch.org_id AND d.id=NEW.doc_id AND d.created_by=batch.requested_by
               AND d.approved_by=batch.approved_by AND d.business_date=batch.business_date)
       OR EXISTS (
           SELECT FROM opening_import_row r
           LEFT JOIN stock_doc_line l ON (l.org_id,l.opening_import_id,l.opening_row_id)=(r.org_id,r.import_id,r.id)
           LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(r.org_id,l.id,NEW.id)
           WHERE r.org_id=batch.org_id AND r.import_id=batch.id AND (r.status<>'posted' OR l.doc_id IS DISTINCT FROM NEW.doc_id
               OR e.id IS NULL OR e.leg_no<>1 OR e.delta_qty<>l.base_qty OR e.delta_value IS DISTINCT FROM l.input_value_minor
               OR (e.quality,e.warehouse_id,e.sku_id,e.lot_id) IS DISTINCT FROM (l.target_quality,l.warehouse_id,l.sku_id,l.lot_id))
       ) THEN RAISE EXCEPTION 'Opening stock must reconcile to its approved import' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER opening_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_opening_posting();

-- Both source tables use the document lock when checking whether its evidence is sealed.
CREATE TRIGGER shipment_source_history BEFORE INSERT OR UPDATE OR DELETE ON shipment_source
    FOR EACH ROW EXECUTE FUNCTION guard_receipt_source();

CREATE FUNCTION check_shipment_posting() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id AND kind='shipment') THEN RETURN NULL; END IF;
    IF NOT EXISTS (SELECT FROM trade_posting t JOIN stock_doc d ON (d.org_id,d.id)=(t.org_id,t.doc_id)
         WHERE t.org_id=NEW.org_id AND t.posting_id=NEW.id AND t.doc_id=NEW.doc_id AND t.trade_type='shipment' AND t.partner_id=d.partner_id)
       OR NOT EXISTS(SELECT FROM stock_doc_line WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id)
       OR EXISTS (
           SELECT FROM stock_doc_line l
           LEFT JOIN shipment_source s ON (s.org_id,s.doc_line_id)=(l.org_id,l.id)
           LEFT JOIN reservation r ON (r.org_id,r.id)=(s.org_id,s.reservation_id)
           LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
           LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(l.org_id,l.id,NEW.id)
           WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id AND (r.id IS NULL OR t.posting_id IS DISTINCT FROM NEW.id
               OR t.sales_line_id IS DISTINCT FROM r.sales_line_id OR t.base_qty<>l.base_qty OR e.id IS NULL
               OR (e.leg_no,e.quality,e.bucket_id,e.delta_qty,e.delta_value) IS DISTINCT FROM
                  (1,'qualified'::text,r.bucket_id,-l.base_qty,-t.cost_minor))
       ) OR EXISTS (
           SELECT FROM (
               SELECT s.reservation_id,sum(l.base_qty) AS qty FROM stock_doc_line l JOIN shipment_source s ON (s.org_id,s.doc_line_id)=(l.org_id,l.id)
               WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id GROUP BY s.reservation_id
           ) picks FULL JOIN (
               SELECT reservation_id,sum(quantity) AS qty FROM reservation_event
               WHERE org_id=NEW.org_id AND posting_id=NEW.id AND kind='ship' GROUP BY reservation_id
           ) events USING(reservation_id) WHERE picks.qty IS DISTINCT FROM events.qty
       ) THEN RAISE EXCEPTION 'Shipment picks, reservations, stock and trade lines must reconcile' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER shipment_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_shipment_posting();

CREATE FUNCTION protect_trade_line() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE sealed timestamptz;
BEGIN
    IF TG_OP='INSERT' THEN
        SELECT sealed_at INTO STRICT sealed FROM posting WHERE org_id=NEW.org_id AND id=NEW.posting_id FOR UPDATE;
        IF sealed IS NULL THEN RETURN NEW; END IF;
    ELSIF TG_OP='UPDATE' AND (to_jsonb(NEW)-'finance_entry_id')=(to_jsonb(OLD)-'finance_entry_id')
        AND (OLD.finance_entry_id IS NULL OR NEW.finance_entry_id IS NOT DISTINCT FROM OLD.finance_entry_id) THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'Trade evidence is immutable apart from its first finance entry link' USING ERRCODE='23514';
END
$$;
CREATE TRIGGER trade_line_history BEFORE INSERT OR UPDATE OR DELETE ON trade_line
    FOR EACH ROW EXECUTE FUNCTION protect_trade_line();

CREATE FUNCTION require_open_shipment_event() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM posting p JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
        WHERE p.org_id=NEW.org_id AND p.id=NEW.posting_id AND d.kind='shipment' AND p.sealed_at IS NULL
        AND p.posted_at=NEW.occurred_at FOR UPDATE OF p)
    THEN RAISE EXCEPTION 'Ship events require their open shipment posting' USING ERRCODE='23514'; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER shipment_event_history BEFORE INSERT ON reservation_event
    FOR EACH ROW WHEN (NEW.kind='ship') EXECUTE FUNCTION require_open_shipment_event();

ALTER TABLE return_source ADD COLUMN bucket_id uuid,
    ADD FOREIGN KEY (org_id,bucket_id,warehouse_id,sku_id,lot_id)
        REFERENCES stock_balance(org_id,id,warehouse_id,sku_id,lot_id);
-- Existing posted returns already record their physical bucket in their stock leg.
UPDATE return_source r SET bucket_id=e.bucket_id FROM stock_entry e
    WHERE e.org_id=r.org_id AND e.doc_line_id=r.doc_line_id AND e.leg_no=1;
CREATE TRIGGER return_source_history BEFORE INSERT OR UPDATE OR DELETE ON return_source
    FOR EACH ROW EXECUTE FUNCTION guard_receipt_source();

CREATE FUNCTION check_return_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE kind text; inbound boolean;
BEGIN
    SELECT d.kind INTO STRICT kind FROM stock_doc d WHERE d.org_id=NEW.org_id AND d.id=NEW.doc_id;
    IF kind NOT IN ('sales_return','purchase_return') THEN RETURN NULL; END IF;
    inbound := kind='sales_return';
    IF NOT EXISTS(SELECT FROM stock_doc_line WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id)
       OR EXISTS(SELECT FROM stock_doc_line l
          LEFT JOIN return_source r ON (r.org_id,r.doc_line_id)=(l.org_id,l.id)
          LEFT JOIN trade_line src ON (src.org_id,src.doc_line_id)=(l.org_id,r.original_line_id)
          LEFT JOIN trade_posting h ON (h.org_id,h.posting_id)=(src.org_id,src.posting_id)
          LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
          LEFT JOIN trade_posting th ON (th.org_id,th.posting_id)=(t.org_id,t.posting_id)
          LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(l.org_id,l.id,NEW.id)
          WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id AND (r.original_line_id IS NULL OR t.posting_id IS DISTINCT FROM NEW.id
             OR t.original_line_id IS DISTINCT FROM r.original_line_id OR t.base_qty<>l.base_qty
             OR (t.sales_line_id,t.purchase_line_id) IS DISTINCT FROM (src.sales_line_id,src.purchase_line_id)
             OR th.trade_type IS DISTINCT FROM kind OR th.partner_id IS DISTINCT FROM h.partner_id
             OR h.trade_type IS DISTINCT FROM CASE WHEN inbound THEN 'shipment' ELSE 'receipt' END
             OR e.id IS NULL OR e.leg_no<>1 OR e.bucket_id IS DISTINCT FROM r.bucket_id
             OR e.delta_qty<>CASE WHEN inbound THEN l.base_qty ELSE -l.base_qty END
             OR e.delta_value<>CASE WHEN inbound THEN t.cost_minor ELSE -t.cost_minor END
             OR (inbound AND (e.quality NOT IN ('pending','quarantined') OR e.quality IS DISTINCT FROM l.target_quality))))
    THEN RAISE EXCEPTION 'Return must match the original trade and its physical stock leg' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER return_posting_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_return_posting();

-- Both operations lock the same original line before checking what remains in pending quality.
CREATE FUNCTION remaining_pending_qty(tenant uuid, source_line uuid) RETURNS numeric
LANGUAGE sql STABLE AS $$
    SELECT coalesce(sum(e.delta_qty),0) FROM stock_entry e
    WHERE e.org_id=tenant AND e.quality='pending'
      AND (e.doc_line_id=source_line OR e.doc_line_id IN (
          SELECT x.doc_line_id FROM inspection i JOIN inspection_disposition x
              ON (x.org_id,x.inspection_id)=(i.org_id,i.id)
              WHERE i.org_id=tenant AND i.source_stock_line_id=source_line
          UNION ALL
          SELECT r.doc_line_id FROM return_source r WHERE r.org_id=tenant AND r.original_line_id=source_line))
      AND NOT EXISTS(SELECT FROM reversal_source rev WHERE rev.org_id=e.org_id AND rev.original_line_id=e.doc_line_id
                     AND rev.effective_posting_id IS NOT NULL)
$$;

CREATE FUNCTION guard_custody_claim() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='INSERT' THEN
        IF NEW.claimed_line_id IS NOT NULL OR NEW.version<>1 THEN
            RAISE EXCEPTION 'New custody receipt must be unclaimed' USING ERRCODE='23514';
        END IF;
        RETURN NEW;
    END IF;
    IF TG_OP='DELETE' OR OLD.claimed_line_id IS NOT NULL OR NEW.claimed_line_id IS NULL
        OR NEW.version<>OLD.version+1 OR (to_jsonb(NEW)-'version'-'claimed_line_id')<>(to_jsonb(OLD)-'version'-'claimed_line_id')
        OR NOT EXISTS(SELECT FROM trade_line t JOIN trade_posting h ON (h.org_id,h.posting_id)=(t.org_id,t.posting_id)
            JOIN posting p ON (p.org_id,p.id)=(h.org_id,h.posting_id) WHERE t.org_id=NEW.org_id AND t.doc_line_id=NEW.claimed_line_id
            AND h.trade_type='sales_return' AND p.sealed_at IS NOT NULL)
    THEN RAISE EXCEPTION 'Custody receipt can only claim a posted sales return once' USING ERRCODE='23514'; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER custody_claim_history BEFORE INSERT OR UPDATE OR DELETE ON unidentified_return
    FOR EACH ROW EXECUTE FUNCTION guard_custody_claim();

ALTER TABLE stock_doc ADD COLUMN last_edited_by uuid,
    ADD FOREIGN KEY (org_id,last_edited_by) REFERENCES member(org_id,id);
ALTER TABLE stock_doc_approval_history ADD COLUMN reviewed_content jsonb;

-- Recover an old loss bucket only where a single immutable outbound leg proves it.
ALTER TABLE stock_doc_line DISABLE TRIGGER stock_line_history;
UPDATE stock_doc_line l SET loss_bucket_id=e.bucket_id
FROM stock_doc d JOIN stock_entry e ON (e.org_id,e.doc_id)=(d.org_id,d.id)
WHERE d.kind='loss' AND d.status='posted' AND e.delta_qty=-l.base_qty
  AND (e.org_id,e.doc_id,e.doc_line_id,e.warehouse_id,e.sku_id,e.lot_id)=(l.org_id,l.doc_id,l.id,l.warehouse_id,l.sku_id,l.lot_id)
  AND l.loss_bucket_id IS NULL AND NOT EXISTS(SELECT FROM stock_entry x
      WHERE (x.org_id,x.doc_line_id)=(l.org_id,l.id) AND x.id<>e.id);
ALTER TABLE stock_doc_line ENABLE TRIGGER stock_line_history;

CREATE FUNCTION loss_review_content(tenant uuid, doc uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object('business_date',d.business_date,'lines',coalesce((
        SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
            'line_id',l.id,'line_no',l.line_no,'warehouse_id',l.warehouse_id,'sku_id',l.sku_id,'sku_description',l.sku_description,
            'loss_bucket_id',l.loss_bucket_id,'quality',b.quality,'tracking_mode',l.tracking_mode,
            'lot_id',CASE WHEN l.tracking_mode='lot' THEN l.lot_id END,'serial_no',CASE WHEN l.tracking_mode='serial' THEN lot.internal_no END,
            'base_qty',l.base_qty::text,'unit_code',l.unit_code,'unit_qty',l.unit_qty::text,'base_per_unit',l.base_per_unit::text,
            'responsible_member_id',l.responsible_member_id,'loss_reason_code',l.loss_reason_code,'reason',l.reason,'evidence_ref',l.evidence_ref))
            ORDER BY l.line_no)
        FROM stock_doc_line l LEFT JOIN stock_balance b ON (b.org_id,b.id)=(l.org_id,l.loss_bucket_id)
        JOIN lot ON (lot.org_id,lot.id)=(l.org_id,l.lot_id) WHERE l.org_id=d.org_id AND l.doc_id=d.id),'[]'::jsonb))
    FROM stock_doc d WHERE d.org_id=tenant AND d.id=doc AND d.kind='loss'
$$;

CREATE FUNCTION protect_loss_lines() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE row_org uuid; row_doc uuid;
BEGIN
    IF TG_OP='DELETE' THEN row_org:=OLD.org_id; row_doc:=OLD.doc_id;
    ELSE row_org:=NEW.org_id; row_doc:=NEW.doc_id; END IF;
    -- guard_stock_line locks the same document, including for edits made outside the HTTP API.
    IF EXISTS(SELECT FROM stock_doc WHERE org_id=row_org AND id=row_doc AND kind='loss' AND status<>'draft' FOR UPDATE) THEN
        RAISE EXCEPTION 'Withdraw the loss document before changing reviewed lines' USING ERRCODE='23514';
    END IF;
    IF TG_OP='DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER stock_line_loss_review BEFORE INSERT OR UPDATE OR DELETE ON stock_doc_line
    FOR EACH ROW EXECUTE FUNCTION protect_loss_lines();

CREATE FUNCTION check_loss_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE d stock_doc%ROWTYPE;
BEGIN
    SELECT * INTO STRICT d FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id;
    IF d.kind<>'loss' THEN RETURN NULL; END IF;
    IF NOT EXISTS (SELECT FROM stock_doc_approval_history h
        WHERE h.org_id=d.org_id AND h.doc_id=d.id AND h.doc_version=d.version-1 AND h.action='approve'
          AND h.actor_id=d.approved_by AND h.reviewed_content=loss_review_content(d.org_id,d.id))
       OR NOT EXISTS (SELECT FROM stock_doc_line WHERE org_id=d.org_id AND doc_id=d.id)
       OR EXISTS (SELECT FROM stock_doc_line l LEFT JOIN stock_entry e
           ON (e.org_id,e.doc_line_id,e.posting_id)=(l.org_id,l.id,NEW.id)
           WHERE l.org_id=d.org_id AND l.doc_id=d.id AND (e.id IS NULL OR e.leg_no<>1 OR e.bucket_id IS DISTINCT FROM l.loss_bucket_id
              OR e.delta_qty<>-l.base_qty OR e.delta_value>0 OR l.loss_reason_code IS NULL OR l.responsible_member_id IS NULL
              OR nullif(btrim(l.evidence_ref),'') IS NULL OR nullif(btrim(l.reason),'') IS NULL))
    THEN RAISE EXCEPTION 'Loss must post exactly the approved document and source buckets' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER loss_posting_check AFTER INSERT ON posting DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_loss_posting();

CREATE FUNCTION guard_loss_transition() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.version<>OLD.version+1 OR (OLD.org_id,OLD.id,OLD.kind,OLD.doc_no,OLD.created_by) IS DISTINCT FROM
        (NEW.org_id,NEW.id,NEW.kind,NEW.doc_no,NEW.created_by)
        OR NOT (CASE OLD.status
            WHEN 'draft' THEN NEW.status IN ('draft','submitted','cancelled')
            WHEN 'submitted' THEN NEW.status IN ('approved','draft','cancelled')
            WHEN 'approved' THEN NEW.status IN ('posted','draft','cancelled')
            ELSE false END)
        OR ((OLD.status,NEW.status)<>('draft','draft') AND
            (to_jsonb(OLD)-'status'-'version'-'approved_by')<>(to_jsonb(NEW)-'status'-'version'-'approved_by'))
        OR (NEW.status IN ('approved','posted') AND NEW.approved_by IS NOT DISTINCT FROM NEW.last_edited_by)
        OR (NEW.status='posted' AND NEW.approved_by IS DISTINCT FROM OLD.approved_by)
    THEN RAISE EXCEPTION 'Invalid loss approval transition or content change' USING ERRCODE='23514'; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER loss_state_machine BEFORE UPDATE ON stock_doc
    FOR EACH ROW WHEN (OLD.kind='loss') EXECUTE FUNCTION guard_loss_transition();

ALTER TABLE member_capability DROP CONSTRAINT member_capability_capability_check,
    ADD CHECK (capability IN ('catalog.manage','opening.import','opening.approve','opening.post','opening.read','recall.contact.read'));

ALTER TABLE recall_case ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK (version > 0);

ALTER TABLE reservation_event DROP CONSTRAINT reservation_event_kind_check,
    ADD CHECK (kind IN ('allocate','release','ship','reverse','expire','realloc','recall'));

-- A system transit warehouse is visible through the dispatch endpoints.
CREATE VIEW lot_business_warehouse AS
    SELECT b.org_id,b.lot_id,b.warehouse_id FROM stock_balance b
    JOIN warehouse w ON (w.org_id,w.id)=(b.org_id,b.warehouse_id) AND NOT w.system_managed
    UNION
    SELECT t.org_id,t.lot_id,endpoint.id FROM transfer_line t
    JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.dispatch_line_id)
    JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id)
    CROSS JOIN LATERAL (VALUES(t.source_warehouse_id),(t.destination_warehouse_id)) endpoint(id);

CREATE INDEX transfer_by_lot ON transfer_line(org_id,lot_id);
CREATE INDEX recall_disposition_shipment ON recall_disposition(org_id,shipment_line_id);

CREATE TRIGGER recall_disposition_append_only BEFORE UPDATE OR DELETE ON recall_disposition
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

CREATE VIEW effective_sales_return AS
SELECT r.org_id,r.original_line_id,r.doc_line_id,r.warehouse_id,r.lot_id,t.base_qty
FROM return_source r JOIN trade_line t ON (t.org_id,t.doc_line_id)=(r.org_id,r.doc_line_id)
WHERE t.sales_line_id IS NOT NULL AND NOT EXISTS (
    SELECT FROM reversal_source x WHERE x.org_id=r.org_id AND x.original_line_id=r.doc_line_id AND x.effective_posting_id IS NOT NULL
);

CREATE VIEW recall_shipment_progress AS
SELECT l.org_id,l.id,l.lot_id,l.warehouse_id,o.id AS order_id,o.partner_id,o.partner_name,l.base_qty,
    r.qty::qty AS returned_qty,d.qty::qty AS destroyed_qty,(l.base_qty-r.qty-d.qty)::qty AS outstanding_qty
FROM stock_doc_line l JOIN shipment_source ss ON (ss.org_id,ss.doc_line_id)=(l.org_id,l.id)
JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
JOIN sales_order_line sl ON (sl.org_id,sl.id)=(t.org_id,t.sales_line_id)
JOIN sales_order o ON (o.org_id,o.id)=(sl.org_id,sl.order_id)
CROSS JOIN LATERAL (SELECT coalesce(sum(base_qty),0) AS qty FROM effective_sales_return
    WHERE org_id=l.org_id AND original_line_id=l.id) r
CROSS JOIN LATERAL (SELECT coalesce(sum(quantity),0) AS qty FROM recall_disposition
    WHERE org_id=l.org_id AND shipment_line_id=l.id AND kind='destroyed') d
WHERE l.tracking_mode='lot' AND NOT EXISTS (
    SELECT FROM reversal_source x WHERE x.org_id=l.org_id AND x.original_line_id=l.id AND x.effective_posting_id IS NOT NULL
);

-- A later, newly permitted shipment must not become part of a former recall.
CREATE TABLE recall_exposure (
    org_id uuid NOT NULL,
    case_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    shipment_line_id uuid NOT NULL,
    PRIMARY KEY (org_id,case_id,shipment_line_id),
    FOREIGN KEY (org_id,case_id,lot_id) REFERENCES recall_lot(org_id,case_id,lot_id),
    FOREIGN KEY (org_id,shipment_line_id) REFERENCES shipment_source(org_id,doc_line_id)
);
INSERT INTO recall_exposure
SELECT c.org_id,c.id,r.lot_id,s.id FROM recall_case c JOIN recall_lot r ON (r.org_id,r.case_id)=(c.org_id,c.id)
JOIN recall_shipment_progress s ON (s.org_id,s.lot_id)=(r.org_id,r.lot_id)
JOIN stock_doc_line l ON (l.org_id,l.id)=(s.org_id,s.id)
JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id)
WHERE c.status IN ('active','closed') AND
    (p.posted_at<=coalesce(c.activated_at,r.released_at,c.closed_at,'infinity'::timestamptz)
     OR EXISTS(SELECT FROM recall_contact n WHERE (n.org_id,n.case_id,n.shipment_line_id)=(c.org_id,c.id,s.id)));
CREATE TRIGGER recall_exposure_immutable BEFORE UPDATE OR DELETE ON recall_exposure
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

CREATE VIEW recall_case_shipment AS
    SELECT e.case_id,s.* FROM recall_exposure e JOIN recall_shipment_progress s
        ON (s.org_id,s.id,s.lot_id)=(e.org_id,e.shipment_line_id,e.lot_id)
    UNION ALL
    SELECT c.id,s.* FROM recall_case c JOIN recall_lot r ON (r.org_id,r.case_id)=(c.org_id,c.id)
    JOIN recall_shipment_progress s ON (s.org_id,s.lot_id)=(r.org_id,r.lot_id) WHERE c.status='draft';

ALTER TABLE recall_contact ADD COLUMN outstanding_reason text,
    ADD COLUMN reviewed_outstanding qty CHECK (reviewed_outstanding>=0);

CREATE TABLE recall_review (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    case_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('close','release')),
    lot_id uuid,
    reason text NOT NULL CHECK (btrim(reason)<>''),
    evidence_ref text NOT NULL CHECK (btrim(evidence_ref)<>''),
    warehouse_ids uuid[] NOT NULL CHECK (cardinality(warehouse_ids)>0),
    snapshot jsonb NOT NULL CHECK (jsonb_typeof(snapshot)='object'),
    requested_by uuid NOT NULL,
    requested_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','approved','rejected','withdrawn')),
    decided_by uuid,
    decided_at timestamptz,
    decision_reason text,
    PRIMARY KEY (org_id,id),
    FOREIGN KEY (org_id,case_id) REFERENCES recall_case(org_id,id),
    FOREIGN KEY (org_id,case_id,lot_id) REFERENCES recall_lot(org_id,case_id,lot_id),
    FOREIGN KEY (org_id,requested_by) REFERENCES member(org_id,id),
    FOREIGN KEY (org_id,decided_by) REFERENCES member(org_id,id),
    CHECK ((kind='release')=(lot_id IS NOT NULL)),
    CHECK ((status='pending')=(decided_by IS NULL) AND (decided_by IS NULL)=(decided_at IS NULL)),
    CHECK (status='pending' OR (status='withdrawn')=(requested_by=decided_by)),
    CHECK (status NOT IN ('rejected','withdrawn') OR nullif(btrim(decision_reason),'') IS NOT NULL)
);
CREATE UNIQUE INDEX recall_pending_review ON recall_review (org_id,case_id,kind,lot_id) NULLS NOT DISTINCT WHERE status='pending';
CREATE INDEX recall_reviews_by_case ON recall_review (org_id,case_id,id);

CREATE FUNCTION protect_recall_review() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' OR OLD.status<>'pending' OR NEW.status='pending'
       OR (to_jsonb(NEW)-ARRAY['status','decided_by','decided_at','decision_reason'])
          IS DISTINCT FROM (to_jsonb(OLD)-ARRAY['status','decided_by','decided_at','decision_reason']) THEN
        RAISE EXCEPTION 'Recall review evidence or decision is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER recall_review_history BEFORE UPDATE OR DELETE ON recall_review FOR EACH ROW EXECUTE FUNCTION protect_recall_review();

CREATE VIEW recall_shipment_check AS
SELECT s.org_id,s.case_id,s.lot_id,s.id AS shipment_line_id,
    CASE WHEN n.notified_at IS NULL OR nullif(btrim(n.evidence_ref),'') IS NULL THEN 'notification_missing'
         WHEN s.outstanding_qty<0 THEN 'quantity_overrun'
         WHEN s.outstanding_qty>0 AND (nullif(btrim(n.outstanding_reason),'') IS NULL OR n.reviewed_outstanding IS DISTINCT FROM s.outstanding_qty)
            THEN 'outstanding_reason_missing'
         WHEN EXISTS(SELECT FROM effective_sales_return r WHERE (r.org_id,r.original_line_id)=(s.org_id,s.id)
             AND NOT EXISTS(SELECT FROM recall_disposition d WHERE (d.org_id,d.return_line_id,d.shipment_line_id,d.quantity)=
                 (r.org_id,r.doc_line_id,r.original_line_id,r.base_qty))) THEN 'return_evidence_missing'
    END AS issue
FROM recall_case_shipment s LEFT JOIN recall_contact n ON (n.org_id,n.case_id,n.shipment_line_id)=(s.org_id,s.case_id,s.id);

ALTER TABLE count_scope ADD COLUMN empty_checked_by uuid,
    ADD COLUMN empty_checked_at timestamptz,
    ADD FOREIGN KEY (org_id,empty_checked_by) REFERENCES member(org_id,id),
    ADD CHECK ((empty_checked_by IS NULL)=(empty_checked_at IS NULL));
ALTER TABLE count_result ADD COLUMN estimated_value_minor bigint CHECK (estimated_value_minor >= 0);
ALTER TABLE stock_doc_approval_history DROP CONSTRAINT stock_doc_approval_history_action_check,
    ADD CHECK (action IN ('submit','approve','reject','withdraw_approval','cancel','confirm'));

CREATE FUNCTION count_review_content(tenant uuid,doc uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object('business_date',d.business_date,'scopes',(
        SELECT jsonb_agg(jsonb_build_object('scope_id',s.id,'warehouse_id',s.warehouse_id,'sku_id',s.sku_id,
            'frozen_by',s.frozen_by,'empty_checked_by',s.empty_checked_by,'results',coalesce((
                SELECT jsonb_agg(jsonb_build_object('bucket_id',r.bucket_id,'lot_id',r.lot_id,'book_qty',r.book_qty::text,
                    'actual_qty',r.actual_qty::text,'counted_by',r.counted_by,'estimated_value_minor',r.estimated_value_minor::text,
                    'version',r.version) ORDER BY r.bucket_id) FROM count_result r WHERE r.org_id=s.org_id AND r.scope_id=s.id
            ),'[]')) ORDER BY s.id) FROM count_scope s WHERE s.org_id=d.org_id AND s.count_doc_id=d.id))
    FROM stock_doc d WHERE d.org_id=tenant AND d.id=doc AND d.kind='count_adjust'
$$;
CREATE FUNCTION guard_count_result() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE state text; scope_state text;
BEGIN
    IF TG_OP='DELETE' THEN RAISE EXCEPTION 'Count observations are retained' USING ERRCODE='23514'; END IF;
    SELECT d.status,s.state INTO STRICT state,scope_state FROM count_scope s JOIN stock_doc d ON (d.org_id,d.id)=(s.org_id,s.count_doc_id)
        WHERE s.org_id=NEW.org_id AND s.id=NEW.scope_id FOR UPDATE OF d;
    IF scope_state<>'frozen' OR (TG_OP='INSERT' AND state<>'draft') OR
        (TG_OP='UPDATE' AND ((NEW.org_id,NEW.scope_id,NEW.bucket_id,NEW.warehouse_id,NEW.sku_id,NEW.lot_id,NEW.book_qty)
         IS DISTINCT FROM (OLD.org_id,OLD.scope_id,OLD.bucket_id,OLD.warehouse_id,OLD.sku_id,OLD.lot_id,OLD.book_qty) OR NOT (
         (state='draft' AND NEW.adjustment_line_id IS NULL) OR
         (state='submitted' AND (to_jsonb(NEW)-'estimated_value_minor')=(to_jsonb(OLD)-'estimated_value_minor')) OR
         (state='approved' AND OLD.adjustment_line_id IS NULL AND NEW.adjustment_line_id IS NOT NULL AND
            (to_jsonb(NEW)-'adjustment_line_id')=(to_jsonb(OLD)-'adjustment_line_id'))))) THEN
        RAISE EXCEPTION 'Count book snapshot or approved observation is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER count_result_history BEFORE INSERT OR UPDATE OR DELETE ON count_result FOR EACH ROW EXECUTE FUNCTION guard_count_result();

CREATE FUNCTION check_count_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE doc stock_doc%ROWTYPE;
BEGIN
    SELECT * INTO STRICT doc FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id;
    IF doc.kind<>'count_adjust' THEN RETURN NULL; END IF;
    IF NOT EXISTS(SELECT FROM stock_doc_approval_history h WHERE h.org_id=doc.org_id AND h.doc_id=doc.id AND h.action='approve'
        AND h.doc_version=doc.version-1 AND h.actor_id=doc.approved_by AND h.reviewed_content=count_review_content(doc.org_id,doc.id))
      OR EXISTS(SELECT FROM count_scope WHERE org_id=doc.org_id AND count_doc_id=doc.id AND state<>'released')
      OR NOT EXISTS(SELECT FROM stock_entry WHERE org_id=doc.org_id AND posting_id=NEW.id)
      OR EXISTS(SELECT FROM count_scope s JOIN count_result r ON (r.org_id,r.scope_id)=(s.org_id,s.id)
        LEFT JOIN stock_entry e ON e.org_id=r.org_id AND e.posting_id=NEW.id AND e.doc_line_id=r.adjustment_line_id AND e.leg_no=1
        WHERE s.org_id=doc.org_id AND s.count_doc_id=doc.id AND (r.actual_qty IS NULL OR (r.actual_qty<>r.book_qty AND
            (e.bucket_id IS DISTINCT FROM r.bucket_id OR e.delta_qty IS DISTINCT FROM r.actual_qty-r.book_qty))))
      OR EXISTS(SELECT FROM stock_entry e WHERE e.org_id=doc.org_id AND e.posting_id=NEW.id AND (e.leg_no<>1 OR NOT EXISTS(
        SELECT FROM count_result r JOIN count_scope s ON (s.org_id,s.id)=(r.org_id,r.scope_id) WHERE r.org_id=e.org_id
        AND s.count_doc_id=doc.id AND r.adjustment_line_id=e.doc_line_id AND r.actual_qty<>r.book_qty))) THEN
        RAISE EXCEPTION 'Count posting does not match the reviewed differences' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER count_posting_integrity AFTER INSERT OR UPDATE ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_count_posting();

CREATE FUNCTION count_participated(tenant uuid, doc uuid, person uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS(SELECT FROM stock_doc_approval_history WHERE org_id=tenant AND doc_id=doc AND action='submit' AND actor_id=person)
        OR EXISTS(SELECT FROM count_scope s LEFT JOIN count_result r ON (s.org_id,s.id)=(r.org_id,r.scope_id)
            WHERE s.org_id=tenant AND s.count_doc_id=doc AND (s.empty_checked_by=person OR r.counted_by=person))
        OR EXISTS(SELECT FROM audit_event WHERE org_id=tenant AND resource_id=doc AND actor_ref=person::text
            AND action IN ('count.record','count.discover','count.submit'))
$$;

ALTER TABLE transfer_line ADD COLUMN planned_bucket_id uuid,
    ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK (version>0),
    ADD FOREIGN KEY(org_id,planned_bucket_id,source_warehouse_id,sku_id,lot_id)
        REFERENCES stock_balance(org_id,id,warehouse_id,sku_id,lot_id);
UPDATE transfer_line t SET planned_bucket_id=e.bucket_id FROM stock_entry e
    WHERE (t.org_id,t.dispatch_line_id)=(e.org_id,e.doc_line_id) AND e.leg_no=1 AND e.delta_qty=-t.dispatched;
CREATE INDEX transfer_source ON transfer_line(org_id,source_warehouse_id,dispatch_line_id);
CREATE INDEX transfer_destination ON transfer_line(org_id,destination_warehouse_id,dispatch_line_id);

-- A transit loss is managed by the receiving business warehouse. Never grant access to a system warehouse.
CREATE VIEW loss_line_scope AS
    SELECT l.org_id,l.id AS line_id,l.doc_id,coalesce(t.destination_warehouse_id,l.warehouse_id) AS warehouse_id,
        t.dispatch_line_id
    FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id) AND d.kind='loss'
    LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id) AND x.action='loss'
    LEFT JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(x.org_id,x.dispatch_line_id);

CREATE TRIGGER transfer_leg_immutable BEFORE UPDATE OR DELETE ON transfer_leg
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

-- The dispatch line identifies the two business warehouses independently of the materialized posting buckets.
CREATE FUNCTION check_transfer_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE doc_kind text; bad boolean;
BEGIN
    SELECT d.kind INTO STRICT doc_kind FROM stock_doc d WHERE d.org_id=NEW.org_id AND d.id=NEW.doc_id;
    IF doc_kind NOT IN ('transfer_dispatch','transfer_receive','transfer_back','loss') THEN RETURN NULL; END IF;
    IF doc_kind='loss' AND NOT EXISTS(SELECT FROM stock_doc_line l JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id)
        WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id) THEN RETURN NULL; END IF;
    SELECT bool_or(
        t.dispatch_line_id IS NULL OR NOT coalesce(w.system_managed AND w.kind='transit',false)
        OR e.id IS NULL OR e.delta_qty<>-l.base_qty
        OR CASE WHEN doc_kind='loss' THEN x.action IS DISTINCT FROM 'loss' OR f.id IS NOT NULL OR e.warehouse_id<>t.transit_warehouse_id
            OR l.loss_bucket_id IS DISTINCT FROM e.bucket_id OR l.loss_reason_code IS DISTINCT FROM 'transit_shortage'
        ELSE f.id IS NULL OR f.delta_qty<>l.base_qty OR f.delta_value<>-e.delta_value
            OR l.source_bucket_id IS DISTINCT FROM e.bucket_id OR l.target_bucket_id IS DISTINCT FROM f.bucket_id
            OR CASE WHEN doc_kind='transfer_dispatch' THEN
                e.warehouse_id<>t.source_warehouse_id OR f.warehouse_id<>t.transit_warehouse_id OR e.quality<>f.quality OR t.dispatched<>l.base_qty
                OR t.planned_bucket_id IS DISTINCT FROM e.bucket_id
            ELSE e.warehouse_id<>t.transit_warehouse_id OR
                (doc_kind='transfer_receive' AND (x.action IS DISTINCT FROM 'receive' OR f.warehouse_id<>t.destination_warehouse_id)) OR
                (doc_kind='transfer_back' AND (x.action IS DISTINCT FROM 'send_back' OR f.warehouse_id<>t.source_warehouse_id)) END END
    ) INTO bad
    FROM stock_doc_line l LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id)
    LEFT JOIN transfer_line t ON t.org_id=l.org_id AND t.dispatch_line_id=CASE WHEN doc_kind='transfer_dispatch' THEN l.id ELSE x.dispatch_line_id END
    LEFT JOIN warehouse w ON (w.org_id,w.id)=(t.org_id,t.transit_warehouse_id)
    LEFT JOIN stock_entry e ON e.org_id=l.org_id AND e.posting_id=NEW.id AND e.doc_line_id=l.id AND e.leg_no=1
    LEFT JOIN stock_entry f ON f.org_id=l.org_id AND f.posting_id=NEW.id AND f.doc_line_id=l.id AND f.leg_no=2
    WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id;
    IF bad IS DISTINCT FROM false OR EXISTS(SELECT FROM stock_entry WHERE org_id=NEW.org_id AND posting_id=NEW.id AND leg_no>2) THEN
        RAISE EXCEPTION 'Transfer posting differs from its dispatch route or legs' USING ERRCODE='23514';
    END IF;
    PERFORM verify_transfer_totals(NEW.org_id,x.dispatch_line_id) FROM transfer_leg x
        JOIN stock_doc_line l ON (l.org_id,l.id)=(x.org_id,x.doc_line_id) WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER transfer_posting_check AFTER INSERT ON posting DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_transfer_posting();
CREATE INDEX warehouse_open_transit ON warehouse(org_id,id) WHERE enabled AND system_managed;

CREATE FUNCTION guard_transfer_line() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' OR (to_jsonb(NEW)-ARRAY['version','received','sent_back','lost']) IS DISTINCT FROM
        (to_jsonb(OLD)-ARRAY['version','received','sent_back','lost']) OR NEW.version<>OLD.version+1 THEN
        RAISE EXCEPTION 'Transfer origin and route are immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER transfer_line_history BEFORE UPDATE OR DELETE ON transfer_line FOR EACH ROW EXECUTE FUNCTION guard_transfer_line();

CREATE FUNCTION verify_transfer_totals(tenant uuid,origin uuid) RETURNS void LANGUAGE plpgsql AS $$
DECLARE consistent boolean;
BEGIN
    SELECT t.received=coalesce(sum(e.delta_qty) FILTER(WHERE x.action='receive'),0)
       AND t.sent_back=coalesce(sum(e.delta_qty) FILTER(WHERE x.action='send_back'),0)
       AND t.lost=-coalesce(sum(e.delta_qty) FILTER(WHERE x.action='loss'),0)
    INTO STRICT consistent FROM transfer_line t
    LEFT JOIN transfer_leg x ON (x.org_id,x.dispatch_line_id)=(t.org_id,t.dispatch_line_id)
    LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(x.org_id,x.doc_line_id)
       AND e.leg_no=CASE x.action WHEN 'loss' THEN 1 ELSE 2 END
       AND NOT EXISTS(SELECT FROM reversal_source r WHERE r.org_id=e.org_id AND r.original_line_id=e.doc_line_id AND r.effective_posting_id IS NOT NULL)
    WHERE t.org_id=tenant AND t.dispatch_line_id=origin GROUP BY t.org_id,t.dispatch_line_id;
    IF NOT consistent THEN RAISE EXCEPTION 'Transfer totals differ from effective movements' USING ERRCODE='23514'; END IF;
    IF EXISTS(SELECT FROM transfer_line t JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(t.org_id,t.dispatch_line_id) AND e.leg_no=2
        JOIN stock_balance b ON (b.org_id,b.id)=(e.org_id,e.bucket_id)
        WHERE t.org_id=tenant AND t.dispatch_line_id=origin AND NOT EXISTS(SELECT FROM reversal_source rev WHERE rev.org_id=tenant
            AND rev.original_line_id=origin AND rev.effective_posting_id IS NOT NULL)
        AND (b.on_hand<>t.dispatched-t.received-t.sent_back-t.lost OR b.value<>(
            SELECT coalesce(sum(m.delta_value),0) FROM stock_entry m WHERE (m.org_id,m.bucket_id)=(b.org_id,b.id)))) THEN
        RAISE EXCEPTION 'Transit bucket differs from its remaining quantity or carried cost' USING ERRCODE='23514';
    END IF;
END $$;
CREATE FUNCTION check_transfer_totals() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM verify_transfer_totals(NEW.org_id,NEW.dispatch_line_id);
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER transfer_line_totals AFTER INSERT OR UPDATE ON transfer_line DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_transfer_totals();

CREATE FUNCTION guard_transfer_origin() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
        JOIN warehouse w ON (w.org_id,w.id)=(l.org_id,NEW.transit_warehouse_id)
        WHERE l.org_id=NEW.org_id AND l.id=NEW.dispatch_line_id AND d.kind='transfer_dispatch' AND d.status='draft'
        AND w.system_managed AND w.kind='transit' AND w.enabled AND l.base_qty=NEW.dispatched AND NEW.planned_bucket_id IS NOT NULL
        AND NEW.received=0 AND NEW.sent_back=0 AND NEW.lost=0 FOR SHARE OF d,w) THEN
        RAISE EXCEPTION 'Invalid transfer origin' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER transfer_origin BEFORE INSERT ON transfer_line FOR EACH ROW EXECUTE FUNCTION guard_transfer_origin();

CREATE FUNCTION guard_transfer_leg() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
        JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(l.org_id,NEW.dispatch_line_id)
        JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(t.org_id,t.dispatch_line_id) AND e.leg_no=2
        WHERE l.org_id=NEW.org_id AND l.id=NEW.doc_line_id AND d.status='draft'
          AND (d.kind,l.warehouse_id)=CASE NEW.action
              WHEN 'receive' THEN ROW('transfer_receive'::text,t.destination_warehouse_id)
              WHEN 'send_back' THEN ROW('transfer_back'::text,t.source_warehouse_id)
              ELSE ROW('loss'::text,t.transit_warehouse_id) END FOR SHARE OF d) THEN
        RAISE EXCEPTION 'Invalid transfer leg source or warehouse' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER transfer_leg_source BEFORE INSERT ON transfer_leg FOR EACH ROW EXECUTE FUNCTION guard_transfer_leg();

CREATE FUNCTION schedule_inventory_daily() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO job_schedule(org_id,job_name,next_run_at) VALUES(NEW.id,'inventory_daily_balance',now())
        ON CONFLICT DO NOTHING;
    RETURN NEW;
END $$;
CREATE TRIGGER organization_inventory_daily AFTER INSERT ON organization FOR EACH ROW EXECUTE FUNCTION schedule_inventory_daily();
INSERT INTO job_schedule(org_id,job_name,next_run_at)
    SELECT id,'inventory_daily_balance',now() FROM organization ON CONFLICT DO NOTHING;
CREATE INDEX daily_bucket_date ON inventory_daily_balance(org_id,warehouse_id,sku_id,lot_id,quality,business_date DESC);

ALTER TABLE report_snapshot ADD COLUMN summary jsonb;
CREATE INDEX report_snapshot_expiry ON report_snapshot(expires_at,org_id,id);
CREATE INDEX command_snapshot_owner ON command_result(org_id,actor_ref,resource_id) WHERE command_type='report.inventory';

ALTER TABLE sales_order ADD COLUMN confirmed_at timestamptz;
WITH evidence AS (
    SELECT org_id,resource_id,occurred_at AS confirmed_at FROM audit_event
    WHERE action='sales.confirm' AND resource_type='sales_order' AND result='succeeded'
    UNION ALL
    SELECT org_id,resource_id,created_at FROM command_result
    WHERE command_type='sales.confirm' AND response_status=200
), first_confirmation AS (
    SELECT org_id,resource_id,min(confirmed_at) AS confirmed_at FROM evidence GROUP BY org_id,resource_id
)
UPDATE sales_order o SET confirmed_at=c.confirmed_at FROM first_confirmation c
WHERE (o.org_id,o.id)=(c.org_id,c.resource_id);
CREATE INDEX sales_order_confirmation ON sales_order(org_id,confirmed_at,id) WHERE confirmed_at IS NOT NULL;
CREATE INDEX sales_report_owner ON command_result(org_id,actor_ref,resource_id) WHERE command_type='report.sales';
CREATE INDEX trade_by_sales_line ON trade_line(org_id,sales_line_id) WHERE sales_line_id IS NOT NULL;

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

ALTER TABLE reversal_request ADD COLUMN next_attempt_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN lease_id uuid,
    ADD COLUMN lease_until timestamptz,
    ADD COLUMN acquire_unresolved boolean NOT NULL DEFAULT true,
    ADD COLUMN last_error text,
    ADD CONSTRAINT reversal_lease_pair CHECK ((lease_id IS NULL)=(lease_until IS NULL));
-- Existing requests can have a remote result that was never recorded locally.
CREATE INDEX reversal_due ON reversal_request(next_attempt_at,org_id,doc_id)
    WHERE state IN ('acquiring','cancelling');

CREATE FUNCTION protect_reversal_source() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE parent stock_doc%ROWTYPE;
BEGIN
    IF TG_OP = 'UPDATE' AND (to_jsonb(OLD)-'effective_posting_id')<>(to_jsonb(NEW)-'effective_posting_id') THEN
        RAISE EXCEPTION 'Reversal source identity is immutable' USING ERRCODE='23514';
    END IF;
    IF TG_OP='DELETE' THEN
        SELECT * INTO STRICT parent FROM stock_doc WHERE org_id=OLD.org_id AND id=OLD.doc_id FOR UPDATE;
    ELSE
        SELECT * INTO STRICT parent FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id FOR UPDATE;
    END IF;
    IF parent.kind='reversal' AND parent.status='draft' AND
       (TG_OP='DELETE' OR NEW.effective_posting_id IS NULL) AND
       (TG_OP='INSERT' OR OLD.effective_posting_id IS NULL) THEN
        IF TG_OP='DELETE' THEN RETURN OLD; END IF;
        RETURN NEW;
    END IF;
    IF TG_OP='UPDATE' AND parent.kind='reversal' AND parent.status='approved'
        AND OLD.effective_posting_id IS NULL AND EXISTS(SELECT FROM posting
            WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id AND id=NEW.effective_posting_id AND sealed_at IS NULL)
    THEN RETURN NEW; END IF;
    RAISE EXCEPTION 'Cannot modify a sealed reversal source' USING ERRCODE='23514';
END $$;
CREATE TRIGGER reversal_source_guard BEFORE INSERT OR UPDATE OR DELETE ON reversal_source
    FOR EACH ROW EXECUTE FUNCTION protect_reversal_source();

CREATE FUNCTION guard_reviewed_reversal_line() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE parent stock_doc%ROWTYPE;
BEGIN
    IF TG_OP='DELETE' THEN
        SELECT * INTO STRICT parent FROM stock_doc WHERE (org_id,id)=(OLD.org_id,OLD.doc_id) FOR SHARE;
    ELSE
        SELECT * INTO STRICT parent FROM stock_doc WHERE (org_id,id)=(NEW.org_id,NEW.doc_id) FOR SHARE;
    END IF;
    IF parent.kind='reversal' AND parent.status<>'draft' THEN
        RAISE EXCEPTION 'Reviewed reversal lines are immutable' USING ERRCODE='23514';
    END IF;
    IF TG_OP='DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER reviewed_reversal_line BEFORE INSERT OR UPDATE OR DELETE ON stock_doc_line
    FOR EACH ROW EXECUTE FUNCTION guard_reviewed_reversal_line();

CREATE FUNCTION check_reversal_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    doc stock_doc%ROWTYPE;
    source_id uuid;
    source_doc uuid;
BEGIN
    SELECT * INTO STRICT doc FROM stock_doc WHERE (org_id,id)=(NEW.org_id,NEW.doc_id);
    IF doc.kind<>'reversal' THEN RETURN NULL; END IF;
    SELECT DISTINCT p.id,p.doc_id INTO STRICT source_id,source_doc FROM reversal_source s
    JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
    JOIN posting p ON (p.org_id,p.doc_id)=(orig.org_id,orig.doc_id)
    WHERE s.org_id=doc.org_id AND s.doc_id=doc.id AND p.sealed_at IS NOT NULL AND p.id<>NEW.id;

    IF NOT EXISTS (SELECT FROM stock_doc_approval_history h WHERE (h.org_id,h.doc_id)=(doc.org_id,doc.id)
        AND h.action='approve' AND h.doc_version=doc.version-1 AND h.actor_id=doc.approved_by
        AND h.actor_id<>doc.created_by)
    OR EXISTS (SELECT FROM stock_doc_line l LEFT JOIN reversal_source s ON (s.org_id,s.doc_line_id)=(l.org_id,l.id)
        LEFT JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
        WHERE (l.org_id,l.doc_id)=(doc.org_id,doc.id) AND (s.effective_posting_id IS DISTINCT FROM NEW.id
        OR (l.warehouse_id,l.sku_id,l.lot_id,l.base_qty,l.line_no,l.unit_code,l.unit_qty,l.base_per_unit,l.tracking_mode)
           IS DISTINCT FROM (orig.warehouse_id,orig.sku_id,orig.lot_id,orig.base_qty,orig.line_no,orig.unit_code,orig.unit_qty,orig.base_per_unit,orig.tracking_mode)))
    OR EXISTS (SELECT FROM stock_doc_line orig WHERE (orig.org_id,orig.doc_id)=(doc.org_id,source_doc)
        AND NOT EXISTS(SELECT FROM reversal_source s WHERE (s.org_id,s.doc_id,s.original_line_id)=(doc.org_id,doc.id,orig.id))) THEN
        RAISE EXCEPTION 'Reversal must cover the entire approved source posting' USING ERRCODE='23514';
    END IF;

    IF EXISTS (WITH expected AS (
        SELECT s.doc_line_id,e.leg_no,e.bucket_id,e.warehouse_id,e.sku_id,e.lot_id,e.quality,-e.delta_qty AS qty,-e.delta_value AS value
        FROM reversal_source s JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(s.org_id,s.original_line_id,source_id)
        WHERE (s.org_id,s.doc_id)=(doc.org_id,doc.id)
    ), actual AS (
        SELECT doc_line_id,leg_no,bucket_id,warehouse_id,sku_id,lot_id,quality,delta_qty AS qty,delta_value AS value
        FROM stock_entry WHERE (org_id,posting_id)=(doc.org_id,NEW.id)
    ) SELECT FROM expected FULL JOIN actual USING (doc_line_id,leg_no,bucket_id,warehouse_id,sku_id,lot_id,quality,qty,value)
      WHERE expected.doc_line_id IS NULL OR actual.doc_line_id IS NULL) THEN
        RAISE EXCEPTION 'Reversal ledger differs from exact inverse of source legs' USING ERRCODE='23514';
    END IF;

    IF EXISTS (SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,source_id)) THEN
        IF NOT EXISTS (SELECT FROM reversal_request r JOIN trade_posting t
            ON (t.org_id,t.doc_id,t.finance_hold_id)=(r.org_id,r.doc_id,r.hold_id)
            WHERE (r.org_id,r.doc_id,r.original_posting_id,r.state)=(doc.org_id,doc.id,source_id,'posted')
              AND t.posting_id=NEW.id AND t.trade_type='reversal')
        OR EXISTS (SELECT FROM reversal_source s
            LEFT JOIN trade_line orig ON (orig.org_id,orig.doc_line_id,orig.posting_id)=(s.org_id,s.original_line_id,source_id)
            LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id,t.posting_id)=(s.org_id,s.doc_line_id,NEW.id)
            WHERE (s.org_id,s.doc_id)=(doc.org_id,doc.id) AND (orig.doc_line_id IS NULL OR t.doc_line_id IS NULL
              OR (t.original_line_id,t.purchase_line_id,t.sales_line_id,t.base_qty,t.net_price_per_base,t.amount_minor,t.cost_minor)
              IS DISTINCT FROM (orig.doc_line_id,orig.purchase_line_id,orig.sales_line_id,orig.base_qty,orig.net_price_per_base,orig.amount_minor,orig.cost_minor))) THEN
            RAISE EXCEPTION 'Reversal trade lines must match the held original' USING ERRCODE='23514';
        END IF;
    ELSIF EXISTS (SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,NEW.id)) THEN
        RAISE EXCEPTION 'Inventory-only reversal cannot create a trade' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER reversal_posting_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_reversal_posting();

-- Use the business warehouse responsible for a transit shortage when authorizing a correction.
CREATE VIEW reversal_original_scope AS
    SELECT l.org_id,l.doc_id,l.id,coalesce(t.destination_warehouse_id,l.warehouse_id) AS warehouse_id
    FROM stock_doc_line l
    LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id) AND x.action='loss'
    LEFT JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(x.org_id,x.dispatch_line_id);

ALTER TABLE stock_doc ADD COLUMN opening_source_version bigint,
    ADD CHECK (opening_source_version IS NULL OR (kind='reversal' AND opening_source_version>0));

CREATE FUNCTION guard_reversal_header() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.kind='reversal' AND OLD.status<>NEW.status AND (
        NEW.version<>OLD.version+1 OR NOT CASE OLD.status
            WHEN 'draft' THEN NEW.status IN ('submitted','cancelled')
            WHEN 'submitted' THEN NEW.status IN ('draft','approved','cancelled')
            WHEN 'approved' THEN NEW.status IN ('posted','cancelled')
            ELSE false END) THEN
        RAISE EXCEPTION 'Invalid reversal status transition' USING ERRCODE='23514';
    END IF;
    IF OLD.kind='reversal' AND (NEW.opening_source_version IS DISTINCT FROM OLD.opening_source_version
        OR NEW.kind<>OLD.kind OR (OLD.status<>'draft' AND
          (to_jsonb(OLD)-ARRAY['version','status','approved_by']) IS DISTINCT FROM
          (to_jsonb(NEW)-ARRAY['version','status','approved_by']))) THEN
        RAISE EXCEPTION 'Reviewed reversal header is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER reversal_header_before_update BEFORE UPDATE ON stock_doc
    FOR EACH ROW EXECUTE FUNCTION guard_reversal_header();

CREATE FUNCTION check_opening_reversal() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' THEN
        IF OLD.status='reversed' OR NEW.status<>'reversed' OR OLD.status<>'posted' OR NEW.version<>OLD.version+1
           OR (to_jsonb(OLD)-ARRAY['version','status','reversed_at','reversal_ref']) IS DISTINCT FROM
              (to_jsonb(NEW)-ARRAY['version','status','reversed_at','reversal_ref'])
           OR NOT EXISTS (SELECT FROM posting p JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
                JOIN reversal_source s ON (s.org_id,s.effective_posting_id)=(p.org_id,p.id)
                JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
                WHERE (p.org_id,p.id)=(NEW.org_id,NEW.reversal_ref) AND d.opening_source_version=OLD.version
                  AND orig.doc_id=OLD.stock_doc_id) THEN
            RAISE EXCEPTION 'Opening baseline requires a matching versioned reversal' USING ERRCODE='23514';
        END IF;
    ELSIF EXISTS (SELECT FROM reversal_source s JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
        JOIN opening_import i ON (i.org_id,i.stock_doc_id)=(orig.org_id,orig.doc_id)
        WHERE (s.org_id,s.effective_posting_id)=(NEW.org_id,NEW.id)
          AND (i.status<>'reversed' OR i.reversal_ref IS DISTINCT FROM NEW.id)) THEN
        RAISE EXCEPTION 'Opening reversal must release the import in the posting transaction' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER opening_reversal_batch AFTER UPDATE ON opening_import DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (OLD.status IN ('posted','reversed') OR NEW.status='reversed') EXECUTE FUNCTION check_opening_reversal();
CREATE CONSTRAINT TRIGGER opening_reversal_posting AFTER INSERT ON posting DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_opening_reversal();

CREATE TABLE trade_receipt_check (
    org_id uuid NOT NULL,
    posting_id uuid NOT NULL,
    aggregate_version bigint NOT NULL,
    event_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    next_check_at timestamptz NOT NULL,
    checked_at timestamptz,
    result text,
    evidence jsonb,
    PRIMARY KEY(org_id,posting_id,aggregate_version),
    FOREIGN KEY(org_id,posting_id,aggregate_version,event_id) REFERENCES outbox(org_id,aggregate_id,aggregate_version,event_id)
);
CREATE INDEX trade_awaiting_receipt ON trade_posting(org_id,posting_id) WHERE finance_status='pending';

CREATE TABLE trade_receipt_discrepancy (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    posting_id uuid NOT NULL,
    aggregate_version bigint NOT NULL,
    reason text NOT NULL,
    observed_at timestamptz NOT NULL DEFAULT now(),
    evidence_hash bytea NOT NULL,
    evidence jsonb NOT NULL,
    PRIMARY KEY(org_id,id),
    UNIQUE(org_id,posting_id,aggregate_version,reason,evidence_hash),
    FOREIGN KEY(org_id,posting_id,aggregate_version) REFERENCES trade_receipt_check(org_id,posting_id,aggregate_version)
);
CREATE TRIGGER receipt_discrepancy_immutable BEFORE UPDATE OR DELETE ON trade_receipt_discrepancy
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

CREATE SCHEMA psi_archive;
REVOKE ALL ON SCHEMA psi_archive FROM PUBLIC;

-- Match chrono's UTC RFC3339 representation (0, 3 or 6 fractional digits for PostgreSQL timestamps).
CREATE FUNCTION psi_event_digest(event uuid, event_type text, tenant uuid, aggregate uuid, version bigint,
    event_time timestamptz, correlation text, body jsonb) RETURNS bytea
LANGUAGE sql STABLE STRICT AS $$
    WITH stamped AS (SELECT event_time AT TIME ZONE 'UTC' AS utc), fraction AS (
        SELECT utc,to_char(utc,'US') AS us FROM stamped
    )
    SELECT sha256(convert_to(jsonb_build_object('event_id',event,'type',event_type,'org_id',tenant,
        'aggregate_id',aggregate,'aggregate_version',version,'occurred_at',to_char(utc,'YYYY-MM-DD"T"HH24:MI:SS') ||
            CASE WHEN us='000000' THEN '' WHEN right(us,3)='000' THEN '.'||left(us,3) ELSE '.'||us END ||'Z',
        'correlation_id',correlation,'payload',body)::text,'UTF8')) FROM fraction
$$;

CREATE TABLE psi_archive.outbox (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    payload jsonb NOT NULL,
    envelope_hash bytea NOT NULL CHECK (octet_length(envelope_hash)=32),
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(org_id,event_id),
    FOREIGN KEY(org_id,event_id) REFERENCES outbox(org_id,event_id)
);
CREATE TABLE psi_archive.consumer_inbox (
    producer text NOT NULL,
    event_id uuid NOT NULL,
    payload jsonb NOT NULL,
    envelope_hash bytea NOT NULL CHECK (octet_length(envelope_hash)=32),
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(producer,event_id),
    FOREIGN KEY(producer,event_id) REFERENCES consumer_inbox(producer,event_id)
);
CREATE TRIGGER archived_outbox_immutable BEFORE UPDATE OR DELETE ON psi_archive.outbox
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER archived_inbox_immutable BEFORE UPDATE OR DELETE ON psi_archive.consumer_inbox
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE INDEX outbox_archive_due ON outbox(delivered_at,event_id) WHERE delivered_at IS NOT NULL AND archived_at IS NULL;
CREATE INDEX inbox_archive_due ON consumer_inbox(processed_at,event_id) WHERE status IN ('applied','rejected') AND archived_at IS NULL;

CREATE TABLE trade_scan_snapshot (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    window_start timestamptz NOT NULL,
    window_end timestamptz NOT NULL CHECK (window_end > window_start),
    read_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    source_watermark text NOT NULL DEFAULT pg_current_snapshot()::text,
    expires_at timestamptz NOT NULL DEFAULT (statement_timestamp() + interval '30 minutes')
);
CREATE INDEX trade_scan_expiry ON trade_scan_snapshot(expires_at);
CREATE TABLE trade_scan_row (
    snapshot_id uuid NOT NULL REFERENCES trade_scan_snapshot(id) ON DELETE CASCADE,
    position bigint NOT NULL CHECK (position > 0),
    cursor_id uuid NOT NULL DEFAULT gen_random_uuid(),
    body jsonb NOT NULL,
    UNIQUE (snapshot_id, cursor_id),
    PRIMARY KEY (snapshot_id, position)
);

-- A historical rejection retains its own reply and due date after a later resubmission.
CREATE FUNCTION psi_trade_observation(tenant uuid, posting uuid, version_no bigint)
RETURNS jsonb LANGUAGE sql STABLE AS $$
SELECT jsonb_build_object('org_id',t.org_id,'posting_id',t.posting_id,'aggregate_version',o.aggregate_version,
           'status',CASE WHEN o.aggregate_version=t.aggregate_version THEN t.finance_status
             WHEN r.event_type='FinanceEntryRejected.v1' THEN 'needs_review'
             WHEN r.event_type='FinanceEntryPosted.v1' THEN 'booked' ELSE 'pending' END,
           'source_event_id',o.event_id,'receipt_event_id',CASE WHEN o.aggregate_version=t.aggregate_version
             THEN t.finance_reply_event_id ELSE r.event_id END,
           'submitted_payload_json',coalesce(o.payload,archive.payload)::text,
           'business_date',d.business_date,'receipt_kind',r.event_type,'receipt_payload_json',coalesce(r.payload,ra.payload)::text,
           'lines',l.lines,'line_count',l.line_count,'total_minor',l.total_minor)
FROM stock_doc d JOIN trade_posting t ON (t.org_id,t.doc_id)=(d.org_id,d.id)
JOIN outbox o ON (o.org_id,o.aggregate_id,o.aggregate_version)=(t.org_id,t.posting_id,version_no)
  AND o.destination='finance' AND o.event_type='TradePosted.v1'
LEFT JOIN psi_archive.outbox archive ON (archive.org_id,archive.event_id)=(o.org_id,o.event_id)
LEFT JOIN consumer_inbox r ON r.org_id=o.org_id AND r.producer='finance'
  AND (r.aggregate_id,r.aggregate_version,r.status)=(o.aggregate_id,o.aggregate_version,'applied')
LEFT JOIN psi_archive.consumer_inbox ra ON (ra.producer,ra.event_id)=(r.producer,r.event_id)
CROSS JOIN LATERAL (
    SELECT count(*) AS line_count,coalesce(sum(x.amount_minor),0)::text AS total_minor,
           coalesce(jsonb_agg(jsonb_build_object(
             'doc_id',x.doc_id,'line_id',x.doc_line_id,'order_line_id',coalesce(x.sales_line_id,x.purchase_line_id),
             'original_line_id',x.original_line_id,'entry_id',CASE WHEN o.aggregate_version=t.aggregate_version THEN x.finance_entry_id END,'partner_id',t.partner_id,
             'currency',t.currency,'entry_type',t.trade_type,'amount_minor',x.amount_minor::text,'cost_minor',x.cost_minor::text,
             'due_on',CASE WHEN o.aggregate_version=t.aggregate_version THEN t.due_on::text ELSE coalesce(o.payload,archive.payload)->>'due_on' END,'base_qty',x.base_qty::text,'net_price_per_base',x.net_price_per_base::text)
             ORDER BY x.doc_line_id),'[]') AS lines
    FROM trade_line x WHERE (x.org_id,x.posting_id)=(t.org_id,t.posting_id)
) l
WHERE (t.org_id,t.posting_id)=(tenant,posting)
$$;

CREATE TABLE rejected_trade_correction (
    org_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    original_posting_id uuid NOT NULL,
    original_version bigint NOT NULL CHECK(original_version>0),
    rejected_event_id uuid NOT NULL,
    proposal jsonb NOT NULL,
    warehouses uuid[] NOT NULL CHECK(cardinality(warehouses)>0),
    next_check_at timestamptz NOT NULL DEFAULT now(),
    attempt_id uuid,
    checked_at timestamptz,
    source_watermark text,
    proof_status text NOT NULL DEFAULT 'awaiting' CHECK(proof_status IN ('awaiting','unconfirmed','verified')),
    replacement_doc_id uuid,
    PRIMARY KEY(org_id,doc_id),
    UNIQUE(org_id,replacement_doc_id),
    FOREIGN KEY(org_id,doc_id) REFERENCES stock_doc(org_id,id),
    FOREIGN KEY(org_id,original_posting_id) REFERENCES trade_posting(org_id,posting_id),
    FOREIGN KEY(org_id,replacement_doc_id) REFERENCES stock_doc(org_id,id),
    CHECK(proof_status<>'verified' OR (checked_at IS NOT NULL AND source_watermark IS NOT NULL AND length(source_watermark)>0))
);
CREATE INDEX rejected_trade_due ON rejected_trade_correction(next_check_at,org_id,doc_id) WHERE proof_status<>'verified';

CREATE FUNCTION protect_rejected_trade_correction() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' OR (OLD.org_id,OLD.doc_id,OLD.original_posting_id,OLD.original_version,OLD.rejected_event_id,OLD.proposal,OLD.warehouses)
        IS DISTINCT FROM (NEW.org_id,NEW.doc_id,NEW.original_posting_id,NEW.original_version,NEW.rejected_event_id,NEW.proposal,NEW.warehouses)
        OR (OLD.proof_status='verified' AND (OLD.proof_status,OLD.checked_at,OLD.source_watermark)
            IS DISTINCT FROM (NEW.proof_status,NEW.checked_at,NEW.source_watermark))
        OR (OLD.replacement_doc_id IS NOT NULL AND NEW.replacement_doc_id IS DISTINCT FROM OLD.replacement_doc_id) THEN
        RAISE EXCEPTION 'Rejected trade correction evidence is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER rejected_trade_evidence BEFORE UPDATE OR DELETE ON rejected_trade_correction
    FOR EACH ROW EXECUTE FUNCTION protect_rejected_trade_correction();

CREATE VIEW current_psi_rejection AS
SELECT t.org_id,t.posting_id,t.aggregate_version,t.current_event_id,i.event_id AS rejection
FROM trade_posting t
JOIN consumer_inbox i ON (i.org_id,i.event_id,i.aggregate_id,i.aggregate_version)=
    (t.org_id,t.finance_reply_event_id,t.posting_id,t.aggregate_version)
JOIN consumer_inbox_progress p ON (p.org_id,p.producer,p.aggregate_id,p.applied_version)=
    (i.org_id,i.producer,i.aggregate_id,i.aggregate_version)
WHERE t.finance_status='needs_review' AND t.finance_reply_version=t.aggregate_version
  AND i.producer='finance' AND i.event_type='FinanceEntryRejected.v1' AND i.status='applied'
  AND NOT EXISTS(SELECT FROM trade_line l WHERE (l.org_id,l.posting_id)=(t.org_id,t.posting_id) AND l.finance_entry_id IS NOT NULL);

CREATE OR REPLACE FUNCTION check_reversal_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    doc stock_doc%ROWTYPE;
    source_id uuid;
    source_doc uuid;
BEGIN
    SELECT * INTO STRICT doc FROM stock_doc WHERE (org_id,id)=(NEW.org_id,NEW.doc_id);
    IF doc.kind<>'reversal' THEN RETURN NULL; END IF;
    SELECT DISTINCT p.id,p.doc_id INTO STRICT source_id,source_doc FROM reversal_source s
    JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
    JOIN posting p ON (p.org_id,p.doc_id)=(orig.org_id,orig.doc_id)
    WHERE s.org_id=doc.org_id AND s.doc_id=doc.id AND p.sealed_at IS NOT NULL AND p.id<>NEW.id;

    IF NOT EXISTS (SELECT FROM stock_doc_approval_history h WHERE (h.org_id,h.doc_id)=(doc.org_id,doc.id)
        AND h.action='approve' AND h.doc_version=doc.version-1 AND h.actor_id=doc.approved_by
        AND h.actor_id<>doc.created_by)
    OR EXISTS (SELECT FROM stock_doc_line l LEFT JOIN reversal_source s ON (s.org_id,s.doc_line_id)=(l.org_id,l.id)
        LEFT JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
        WHERE (l.org_id,l.doc_id)=(doc.org_id,doc.id) AND (s.effective_posting_id IS DISTINCT FROM NEW.id
        OR (l.warehouse_id,l.sku_id,l.lot_id,l.base_qty,l.line_no,l.unit_code,l.unit_qty,l.base_per_unit,l.tracking_mode)
           IS DISTINCT FROM (orig.warehouse_id,orig.sku_id,orig.lot_id,orig.base_qty,orig.line_no,orig.unit_code,orig.unit_qty,orig.base_per_unit,orig.tracking_mode)))
    OR EXISTS (SELECT FROM stock_doc_line orig WHERE (orig.org_id,orig.doc_id)=(doc.org_id,source_doc)
        AND NOT EXISTS(SELECT FROM reversal_source s WHERE (s.org_id,s.doc_id,s.original_line_id)=(doc.org_id,doc.id,orig.id))) THEN
        RAISE EXCEPTION 'Reversal must cover the entire approved source posting' USING ERRCODE='23514';
    END IF;

    IF EXISTS (WITH expected AS (
        SELECT s.doc_line_id,e.leg_no,e.bucket_id,e.warehouse_id,e.sku_id,e.lot_id,e.quality,-e.delta_qty AS qty,-e.delta_value AS value
        FROM reversal_source s JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(s.org_id,s.original_line_id,source_id)
        WHERE (s.org_id,s.doc_id)=(doc.org_id,doc.id)
    ), actual AS (
        SELECT doc_line_id,leg_no,bucket_id,warehouse_id,sku_id,lot_id,quality,delta_qty AS qty,delta_value AS value
        FROM stock_entry WHERE (org_id,posting_id)=(doc.org_id,NEW.id)
    ) SELECT FROM expected FULL JOIN actual USING (doc_line_id,leg_no,bucket_id,warehouse_id,sku_id,lot_id,quality,qty,value)
      WHERE expected.doc_line_id IS NULL OR actual.doc_line_id IS NULL) THEN
        RAISE EXCEPTION 'Reversal ledger differs from exact inverse of source legs' USING ERRCODE='23514';
    END IF;

    IF EXISTS(SELECT FROM rejected_trade_correction WHERE (org_id,doc_id)=(doc.org_id,doc.id)) THEN
        IF NOT EXISTS(SELECT FROM rejected_trade_correction c
            JOIN current_psi_rejection r ON (r.org_id,r.posting_id,r.aggregate_version,r.rejection)=
                (c.org_id,c.original_posting_id,c.original_version,c.rejected_event_id)
            JOIN trade_posting n ON (n.org_id,n.doc_id,n.supersedes_posting_id)=(c.org_id,c.replacement_doc_id,c.original_posting_id)
            JOIN posting p ON (p.org_id,p.id)=(n.org_id,n.posting_id)
            JOIN outbox e ON (e.org_id,e.aggregate_id,e.aggregate_version)=(n.org_id,n.posting_id,1)
            WHERE (c.org_id,c.doc_id,c.original_posting_id)=(doc.org_id,doc.id,source_id) AND c.proof_status='verified'
              AND p.sealed_at IS NOT NULL AND n.trade_type=c.proposal->'corrected'->>'kind'
              AND e.payload->>'supersedes_posting_id'=source_id::text AND n.aggregate_version=1
              AND e.payload->>'supersedes_rejection_id'=c.rejected_event_id::text
              AND e.payload->>'supersedes_version'=c.original_version::text)
            OR EXISTS(SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,NEW.id))
            OR EXISTS(SELECT FROM reversal_request WHERE (org_id,doc_id)=(doc.org_id,doc.id)) THEN
            RAISE EXCEPTION 'A verified rejected trade needs one linked replacement and an inventory-only inverse' USING ERRCODE='23514';
        END IF;
    ELSIF EXISTS (SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,source_id)) THEN
        IF NOT EXISTS (SELECT FROM reversal_request r JOIN trade_posting t
            ON (t.org_id,t.doc_id,t.finance_hold_id)=(r.org_id,r.doc_id,r.hold_id)
            WHERE (r.org_id,r.doc_id,r.original_posting_id,r.state)=(doc.org_id,doc.id,source_id,'posted')
              AND t.posting_id=NEW.id AND t.trade_type='reversal')
        OR EXISTS (SELECT FROM reversal_source s
            LEFT JOIN trade_line orig ON (orig.org_id,orig.doc_line_id,orig.posting_id)=(s.org_id,s.original_line_id,source_id)
            LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id,t.posting_id)=(s.org_id,s.doc_line_id,NEW.id)
            WHERE (s.org_id,s.doc_id)=(doc.org_id,doc.id) AND (orig.doc_line_id IS NULL OR t.doc_line_id IS NULL
              OR (t.original_line_id,t.purchase_line_id,t.sales_line_id,t.base_qty,t.net_price_per_base,t.amount_minor,t.cost_minor)
              IS DISTINCT FROM (orig.doc_line_id,orig.purchase_line_id,orig.sales_line_id,orig.base_qty,orig.net_price_per_base,orig.amount_minor,orig.cost_minor))) THEN
            RAISE EXCEPTION 'Reversal trade lines must match the held original' USING ERRCODE='23514';
        END IF;
    ELSIF EXISTS (SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,NEW.id)) THEN
        RAISE EXCEPTION 'Inventory-only reversal cannot create a trade' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;

CREATE FUNCTION check_trade_successor() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.supersedes_posting_id IS NOT NULL AND NOT EXISTS (
        SELECT FROM rejected_trade_correction c JOIN posting p ON (p.org_id,p.doc_id)=(c.org_id,c.doc_id)
        WHERE (c.org_id,c.replacement_doc_id,c.original_posting_id)=(NEW.org_id,NEW.doc_id,NEW.supersedes_posting_id)
          AND c.proof_status='verified' AND p.sealed_at IS NOT NULL) THEN
        RAISE EXCEPTION 'Replacement must be committed with the approved inventory reversal' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER trade_successor_check AFTER INSERT OR UPDATE OF supersedes_posting_id ON trade_posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_trade_successor();

CREATE FUNCTION guard_replaced_trade() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.supersedes_posting_id IS DISTINCT FROM NEW.supersedes_posting_id OR
       (NEW IS DISTINCT FROM OLD AND EXISTS(SELECT FROM trade_posting n WHERE n.org_id=OLD.org_id AND n.supersedes_posting_id=OLD.posting_id)) THEN
        RAISE EXCEPTION 'Original rejected posting and replacement link are final' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER replaced_trade_history BEFORE UPDATE ON trade_posting
    FOR EACH ROW EXECUTE FUNCTION guard_replaced_trade();

ALTER TABLE alert
    ADD COLUMN scope_warehouse_id uuid,
    ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK(version > 0),
    ADD COLUMN last_scan_id uuid,
    ADD FOREIGN KEY(org_id,scope_warehouse_id) REFERENCES warehouse(org_id,id);
-- Older scanners used the same business key before warehouse scope was stored separately.
UPDATE alert a SET scope_warehouse_id=coalesce(t.destination_warehouse_id,w.id),last_scan_id=a.id
FROM warehouse w LEFT JOIN transfer_line t ON (t.org_id,t.transit_warehouse_id)=(w.org_id,w.id)
WHERE a.org_id=w.org_id AND a.kind='expiry' AND split_part(a.dedup_key,':',1)='expiry'
    AND split_part(a.dedup_key,':',2)=w.id::text AND split_part(a.dedup_key,':',3)=a.subject_id::text;
CREATE INDEX alert_warehouse_list ON alert(org_id,scope_warehouse_id,id DESC);
CREATE INDEX alert_in_app_pending ON alert_delivery(created_at,org_id,alert_id)
    WHERE channel='in_app' AND status='pending';
CREATE INDEX alert_in_app_inbox ON alert_delivery(org_id,target_ref,alert_id DESC)
    WHERE channel='in_app' AND status='sent';
CREATE FUNCTION schedule_expiry_scan() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO job_schedule(org_id,job_name,next_run_at) VALUES(NEW.id,'expiry_scan',now());
    RETURN NEW;
END $$;
CREATE TRIGGER organization_expiry_scan AFTER INSERT ON organization
    FOR EACH ROW EXECUTE FUNCTION schedule_expiry_scan();
INSERT INTO job_schedule(org_id,job_name,next_run_at)
SELECT id,'expiry_scan',now() FROM organization ON CONFLICT DO NOTHING;

ALTER TABLE alert_delivery
    DROP CONSTRAINT alert_delivery_status_check,
    ADD CHECK(status IN ('pending','sending','sent','failed','review','stopped')),
    ADD COLUMN member_id uuid,
    ADD COLUMN route_hash text,
    ADD COLUMN notice jsonb,
    ADD COLUMN attempt_id uuid,
    ADD COLUMN lease_until timestamptz,
    ADD COLUMN next_attempt_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN first_attempt_at timestamptz,
    ADD COLUMN attempts_at_review integer NOT NULL DEFAULT 0 CHECK(attempts_at_review BETWEEN 0 AND attempts),
    ADD COLUMN uncertain boolean NOT NULL DEFAULT false,
    ADD FOREIGN KEY(org_id,member_id) REFERENCES member(org_id,id),
    ADD CHECK((attempt_id IS NULL)=(lease_until IS NULL)),
    ADD CHECK(status<>'sending' OR (channel<>'in_app' AND attempt_id IS NOT NULL AND notice IS NOT NULL));
CREATE INDEX alert_external_due ON alert_delivery(channel,next_attempt_at,org_id,alert_id)
    WHERE channel<>'in_app' AND status IN ('pending','failed','sending') AND notice IS NOT NULL;

CREATE TABLE psi_archive.alert (
    org_id uuid NOT NULL REFERENCES organization(id),
    alert_id uuid NOT NULL,
    evidence jsonb NOT NULL,
    evidence_sha256 bytea NOT NULL,
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(org_id,alert_id),
    CHECK ((evidence->'alert'->>'org_id') IS NOT DISTINCT FROM org_id::text),
    CHECK ((evidence->'alert'->>'id') IS NOT DISTINCT FROM alert_id::text),
    CHECK (jsonb_typeof(evidence->'deliveries') IS NOT DISTINCT FROM 'array'),
    CHECK (evidence_sha256=sha256(convert_to(evidence::text,'UTF8')))
);
CREATE TRIGGER archived_alert_immutable BEFORE UPDATE OR DELETE ON psi_archive.alert
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE INDEX alert_archive_due ON alert(resolved_at,org_id,id) WHERE status='resolved';
CREATE INDEX alert_archive_delivery_check ON alert_delivery(org_id,alert_id)
    WHERE status IN ('pending','sending','failed','review');

ALTER TABLE report_dirty ADD COLUMN dirty_since timestamptz;
UPDATE report_dirty SET dirty_since=marked_at;
ALTER TABLE report_dirty ALTER COLUMN dirty_since SET DEFAULT now(),
    ALTER COLUMN dirty_since SET NOT NULL;

CREATE TABLE psi_archive.audit_month (
    first_day date PRIMARY KEY CHECK (extract(day FROM first_day)=1),
    seal_id uuid NOT NULL UNIQUE,
    sealed_at timestamptz NOT NULL DEFAULT now(),
    detached_at timestamptz,
    file_sha256 text,
    row_count bigint CHECK (row_count>=0),
    CHECK ((detached_at IS NULL)=(file_sha256 IS NULL)),
    CHECK ((detached_at IS NULL)=(row_count IS NULL)),
    CHECK (file_sha256 IS NULL OR file_sha256 ~ '^[0-9a-f]{64}$')
);

CREATE TRIGGER audit_month_seal_immutable BEFORE DELETE OR UPDATE OF first_day,seal_id,sealed_at ON psi_archive.audit_month
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER audit_month_receipt_immutable BEFORE UPDATE ON psi_archive.audit_month
    FOR EACH ROW WHEN (OLD.detached_at IS NOT NULL) EXECUTE FUNCTION psi_reject_history_change();

CREATE TRIGGER audit_event_no_truncate BEFORE TRUNCATE ON public.audit_event
    FOR EACH STATEMENT EXECUTE FUNCTION psi_reject_history_change();
DO $$
DECLARE child regclass;
BEGIN
    FOR child IN SELECT inhrelid::regclass FROM pg_inherits WHERE inhparent='public.audit_event'::regclass LOOP
        EXECUTE format('CREATE TRIGGER audit_event_no_truncate BEFORE TRUNCATE ON %s
            FOR EACH STATEMENT EXECUTE FUNCTION public.psi_reject_history_change()',child);
    END LOOP;
END $$;

CREATE OR REPLACE FUNCTION ensure_psi_partitions(month_start date) RETURNS void
LANGUAGE plpgsql SET timezone = 'UTC' SET search_path = pg_catalog, public AS $$
DECLARE
    first_day date := date_trunc('month', month_start)::date;
    next_month date := (first_day + interval '1 month')::date;
    suffix text := to_char(first_day, 'YYYY_MM');
    parent text;
    child text;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('psi_monthly_partitions', 0));
    FOREACH parent IN ARRAY ARRAY['audit_event','inventory_daily_balance'] LOOP
        IF parent='audit_event' AND EXISTS (
            SELECT FROM psi_archive.audit_month m WHERE m.first_day=date_trunc('month',month_start)::date
                AND m.detached_at IS NOT NULL
        ) THEN
            CONTINUE;
        END IF;
        child := parent || '_' || suffix;
        IF to_regclass(format('public.%I',child)) IS NULL THEN
            EXECUTE format('CREATE TABLE public.%I PARTITION OF public.%I FOR VALUES FROM (%L) TO (%L)',
                child,parent,first_day,next_month);
            IF parent='audit_event' THEN
                EXECUTE format('CREATE TRIGGER audit_event_no_truncate BEFORE TRUNCATE ON public.%I
                    FOR EACH STATEMENT EXECUTE FUNCTION public.psi_reject_history_change()',child);
            END IF;
        ELSIF NOT EXISTS (SELECT FROM pg_inherits
            WHERE inhrelid=to_regclass(format('public.%I',child)) AND inhparent=to_regclass(format('public.%I',parent))
                AND NOT inhdetachpending) THEN
            RAISE EXCEPTION 'relation % is not an attached partition of %',child,parent;
        END IF;
    END LOOP;
END
$$;

SELECT ensure_psi_partitions(((now() AT TIME ZONE 'UTC') + (n * interval '1 month'))::date)
FROM generate_series(0,3) n;

CREATE INDEX outbox_dead_letter_review
    ON outbox_dead_letter(org_id,destination,status,last_failed_at DESC,event_id DESC);
CREATE INDEX inbox_dead_letter_review
    ON consumer_inbox(org_id,producer,dead_at DESC,event_id DESC) WHERE status='dead';

CREATE TABLE psi_archive.outbox_dead_letter (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    destination text NOT NULL,
    failed_at timestamptz NOT NULL,
    evidence jsonb NOT NULL,
    evidence_sha256 bytea NOT NULL,
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(org_id,event_id,destination),
    FOREIGN KEY(org_id,event_id) REFERENCES outbox(org_id,event_id),
    CHECK ((evidence->>'org_id') IS NOT DISTINCT FROM org_id::text),
    CHECK ((evidence->>'event_id') IS NOT DISTINCT FROM event_id::text),
    CHECK ((evidence->>'destination') IS NOT DISTINCT FROM destination),
    CHECK (evidence_sha256=sha256(convert_to(evidence::text,'UTF8')))
);
CREATE TRIGGER archived_dead_letters_immutable BEFORE UPDATE OR DELETE ON psi_archive.outbox_dead_letter
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE INDEX dead_letter_archive_due ON outbox_dead_letter(replayed_at,org_id,event_id)
    WHERE status='replayed';
CREATE INDEX archived_dead_letter_review ON psi_archive.outbox_dead_letter
    (org_id,destination,failed_at DESC,event_id DESC);

-- PostgreSQL row locks require UPDATE on at least one column. These identity
-- columns provide a lock privilege without allowing their values to change.
DO $$
DECLARE relation text; key_column text;
BEGIN
    FOR relation,key_column IN VALUES
        ('organization','id'),('member_role','org_id'),('member_capability','org_id'),('warehouse_grant','org_id'),
        ('sku_unit','org_id'),('partner','id'),('stock_control','org_id'),
        ('receipt_source','doc_line_id'),('shipment_source','doc_line_id'),
        ('lot','id'),('sales_order_line','id'),('transfer_line','dispatch_line_id'),
        ('member_directory_ref','token_hash'),('report_snapshot','id'),('trade_scan_snapshot','id')
    LOOP
        EXECUTE format('CREATE TRIGGER runtime_lock_key_immutable BEFORE UPDATE OF %I ON public.%I
            FOR EACH ROW WHEN (OLD.%I IS DISTINCT FROM NEW.%I)
            EXECUTE FUNCTION public.psi_reject_history_change()',key_column,relation,key_column,key_column);
    END LOOP;
END
$$;

ALTER TABLE member_capability DROP CONSTRAINT member_capability_capability_check,
    ADD CHECK (capability IN ('catalog.manage','opening.import','opening.approve',
        'opening.post','opening.read','recall.contact.read','trace.export'));

CREATE TABLE trace_export (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    member_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    warehouse_ids uuid[] NOT NULL CHECK (cardinality(warehouse_ids)>0),
    include_cost boolean NOT NULL,
    include_contacts boolean NOT NULL,
    contact_cases uuid[],
    requested_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL CHECK (expires_at>requested_at),
    status text NOT NULL DEFAULT 'queued' CHECK (status IN ('queued','running','ready','failed')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 3),
    retry_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    lease_id uuid,
    lease_until timestamptz,
    snapshot_at timestamptz,
    generated_at timestamptz,
    row_count bigint CHECK (row_count>=0),
    byte_count bigint CHECK (byte_count>0),
    sha256 bytea CHECK (octet_length(sha256)=32),
    object_etag text,
    error_code text,
    object_deleted_at timestamptz,
    PRIMARY KEY (org_id,id),
    FOREIGN KEY (org_id,member_id) REFERENCES member(org_id,id),
    FOREIGN KEY (org_id,lot_id) REFERENCES lot(org_id,id),
    CHECK ((status IN ('running','ready'))=(lease_id IS NOT NULL)),
    CHECK ((status='running')=(lease_until IS NOT NULL)),
    CHECK ((status='failed')=(error_code IS NOT NULL)),
    CHECK ((status='ready')=(snapshot_at IS NOT NULL AND generated_at IS NOT NULL AND
        row_count IS NOT NULL AND byte_count IS NOT NULL AND sha256 IS NOT NULL AND
        object_etag IS NOT NULL AND contact_cases IS NOT NULL)),
    CHECK (object_deleted_at IS NULL OR status='ready')
);
CREATE INDEX trace_export_claim ON trace_export (retry_at,id) WHERE status IN ('queued','running');
CREATE INDEX trace_export_cleanup ON trace_export (expires_at,id) WHERE status='ready' AND object_deleted_at IS NULL;
CREATE INDEX trace_export_quota ON trace_export (org_id,member_id,requested_at);


-- 命令回执保留及仓库权限读模型
CREATE INDEX command_receipt_retention ON public.command_result (created_at,org_id,actor_ref,command_type,idem_key)
    WHERE receipt_pruned_at IS NULL AND response_status IS NOT NULL;

-- Preserve the original key and request hash, and preserve report expiry for the owner.
CREATE FUNCTION public.prune_command_receipts() RETURNS bigint
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, public AS $$
    WITH expired AS (
        SELECT org_id,actor_ref,command_type,idem_key FROM public.command_result
        WHERE receipt_pruned_at IS NULL AND response_status IS NOT NULL
            AND created_at < statement_timestamp()-interval '180 days'
        ORDER BY created_at,org_id,actor_ref,command_type,idem_key
        LIMIT 250 FOR UPDATE SKIP LOCKED
    ), pruned AS (
        UPDATE public.command_result r
        SET receipt_pruned_at=statement_timestamp(), response_status=410,
            response_body=jsonb_strip_nulls(jsonb_build_object(
                'code','COMMAND_RECEIPT_EXPIRED',
                'expires_at', CASE WHEN r.command_type IN ('report.inventory','report.sales')
                                   THEN r.response_body->'expires_at' END
            ))
        FROM expired e WHERE (r.org_id,r.actor_ref,r.command_type,r.idem_key)
            =(e.org_id,e.actor_ref,e.command_type,e.idem_key)
        RETURNING 1
    )
    SELECT count(*) FROM pruned;
$$;

REVOKE EXECUTE ON FUNCTION public.prune_command_receipts() FROM PUBLIC;

-- Business users receive grants on physical warehouses. Callers choose whether
-- historical reads include inactive warehouses and how to derive virtual transit.
CREATE VIEW public.business_warehouse_grant WITH (security_invoker = true) AS
SELECT g.org_id,g.member_id,g.warehouse_id,w.enabled,w.kind
FROM public.warehouse_grant g
JOIN public.warehouse w ON (w.org_id,w.id)=(g.org_id,g.warehouse_id)
WHERE NOT w.system_managed;
