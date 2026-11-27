INSERT INTO organization (id, name) VALUES ('00000000-0000-0000-0000-000000000001', '测试企业');
INSERT INTO member (org_id,id,issuer,subject)
VALUES ('00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000002','https://issuer.test','00000000-0000-0000-0000-000000000003');
INSERT INTO member_role SELECT org_id,id,'purchaser' FROM member;
INSERT INTO warehouse (org_id,id,code,name,timezone,kind)
SELECT id,'00000000-0000-0000-0000-000000000004','WH','测试仓','Asia/Shanghai','saleable' FROM organization;
INSERT INTO warehouse_grant SELECT m.org_id,m.id,w.id FROM member m JOIN warehouse w USING (org_id);
INSERT INTO partner (org_id,id,code,name,is_supplier)
SELECT id,'00000000-0000-0000-0000-000000000005','SUP','测试供应商',true FROM organization;
INSERT INTO sku (org_id,id,code,name,specification,base_unit,qty_scale,tracking_mode,expiry_required,shelf_life_rule,rule_version,min_receipt_days,min_ship_days,warning_days)
SELECT id,'00000000-0000-0000-0000-000000000006','A','商品','测试规格','件',0,'quantity',false,'{}',1,0,0,0 FROM organization;
INSERT INTO sku_unit SELECT org_id,id,'件','fixed',1 FROM sku;
