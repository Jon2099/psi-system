ALTER TABLE sku ADD COLUMN catalog_version bigint NOT NULL DEFAULT 1 CHECK (catalog_version > 0);
ALTER TABLE partner ADD COLUMN catalog_version bigint NOT NULL DEFAULT 1 CHECK (catalog_version > 0);
ALTER TABLE warehouse ADD COLUMN catalog_version bigint NOT NULL DEFAULT 1 CHECK (catalog_version > 0);

CREATE INDEX catalog_purchase_warehouse ON purchase_order_line (org_id, warehouse_id);
CREATE INDEX catalog_sales_warehouse ON sales_order_line (org_id, warehouse_id);
