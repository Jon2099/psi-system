CREATE FUNCTION pg_temp.fixture_id(n int) RETURNS uuid LANGUAGE sql IMMUTABLE
AS $$ SELECT lpad(to_hex(n),32,'0')::uuid $$;

UPDATE sku SET tracking_mode='lot';
INSERT INTO warehouse(org_id,id,code,name,timezone,kind,system_managed)
VALUES (pg_temp.fixture_id(1),pg_temp.fixture_id(7),'DEST','收货仓','Asia/Shanghai','saleable',false),
       (pg_temp.fixture_id(1),pg_temp.fixture_id(8),'TRANSIT','在途仓','Asia/Shanghai','transit',true);
INSERT INTO lot(org_id,id,sku_id,internal_no,tracking_mode,label_snapshot,first_received_at,recall_status)
SELECT org_id,pg_temp.fixture_id(10),id,'A','lot','{}',now(),'blocked' FROM sku;
INSERT INTO stock_control(org_id,warehouse_id,sku_id)
SELECT w.org_id,w.id,s.id FROM warehouse w JOIN sku s USING(org_id);
INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,quality,on_hand,value)
SELECT org_id,pg_temp.fixture_id(b),pg_temp.fixture_id(w),id,pg_temp.fixture_id(10),'qualified',qty,qty*100
FROM sku CROSS JOIN (VALUES (11,4,3),(12,8,2)) stock(b,w,qty);

INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by)
SELECT org_id,pg_temp.fixture_id(20),'T1','transfer_dispatch','draft',current_date,id FROM member;
INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_qty,unit_code,sku_description)
SELECT org_id,pg_temp.fixture_id(21),pg_temp.fixture_id(20),1,pg_temp.fixture_id(4),id,pg_temp.fixture_id(10),2,2,base_unit,name FROM sku;
INSERT INTO transfer_line(org_id,dispatch_line_id,transit_warehouse_id,source_warehouse_id,destination_warehouse_id,sku_id,lot_id,dispatched,planned_bucket_id)
SELECT org_id,pg_temp.fixture_id(21),pg_temp.fixture_id(8),pg_temp.fixture_id(4),pg_temp.fixture_id(7),id,pg_temp.fixture_id(10),2,pg_temp.fixture_id(11) FROM sku;
UPDATE stock_doc_line SET source_bucket_id=pg_temp.fixture_id(11),target_bucket_id=pg_temp.fixture_id(12);
INSERT INTO posting(org_id,id,doc_id,posted_at,posted_by)
SELECT org_id,pg_temp.fixture_id(22),pg_temp.fixture_id(20),now(),id FROM member;
INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
SELECT b.org_id,pg_temp.fixture_id(30+n),pg_temp.fixture_id(22),pg_temp.fixture_id(20),pg_temp.fixture_id(21),n,
       b.id,b.warehouse_id,b.quality,b.sku_id,b.lot_id,qty,qty*100,now()
FROM (VALUES (1,11,-2),(2,12,2)) legs(n,bucket,qty) JOIN stock_balance b ON b.id=pg_temp.fixture_id(bucket);
UPDATE stock_doc SET status='posted' WHERE id=pg_temp.fixture_id(20);
UPDATE posting SET sealed_at=now() WHERE id=pg_temp.fixture_id(22);

-- IDs are scoped to each table. A cursor must also distinguish the evidence type.
INSERT INTO recall_case(org_id,id,case_no,status,reason,created_by,activated_at)
SELECT org_id,pg_temp.fixture_id(11),'RC1','active','供应商召回',id,now() FROM member;
INSERT INTO recall_lot(org_id,case_id,lot_id)
SELECT org_id,pg_temp.fixture_id(11),id FROM lot;

-- Producer labels may repeat across manufacturers of the same SKU.
UPDATE partner SET is_producer=true;
INSERT INTO partner(org_id,id,code,name,is_producer) SELECT id,pg_temp.fixture_id(40),'P2','另一生产商',true FROM organization;
UPDATE lot SET producer_id=pg_temp.fixture_id(5),supplier_lot_no='LOT-42' WHERE id=pg_temp.fixture_id(10);
INSERT INTO lot(org_id,id,sku_id,internal_no,producer_id,supplier_lot_no,label_snapshot,first_received_at)
SELECT org_id,pg_temp.fixture_id(41),id,'B',pg_temp.fixture_id(40),'LOT-42','{}',now() FROM sku;
INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,quality,on_hand,value)
SELECT org_id,pg_temp.fixture_id(42),pg_temp.fixture_id(7),id,pg_temp.fixture_id(41),'qualified',9,900 FROM sku;
