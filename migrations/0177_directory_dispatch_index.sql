-- 全テナントの実行候補を、巡回カーソルの順で必要な件数だけ読む。
CREATE INDEX directory_admin_operation_dispatch
    ON directory_admin_operation (created_at, tenant_id, org, operation_id)
    WHERE state IN ('pending', 'running');
