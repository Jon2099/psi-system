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
