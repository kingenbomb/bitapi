-- One projection for backfill, new calls and exact partial-day windows.
-- Keep unreported cache and timing values NULL. Never reprice a call.
CREATE VIEW usage_samples AS
WITH facts AS (
    SELECT id,user_id,api_key_id,model,channel,created_at,input_tokens,output_tokens,
           cost,actual_cost,duration_ms,upstream_account_id,account_cost,
           {snapshot}{filters}
      FROM usage_logs {projection}
), samples AS (
    SELECT *,json_extract(snap,'$.total_ctx') ctx,json_extract(snap,'$.frt_ms') frt,
           json_extract(snap,'$.cache_read_tokens') rd,
           CASE WHEN json_extract(snap,'$.cache_usage_version')>0 OR json_extract(snap,'$.cache_write_tokens')<>0
                THEN json_extract(snap,'$.cache_write_tokens') END wr
      FROM facts
)
SELECT id, user_id, api_key_id, model, channel,upstream_account_id,
       CASE WHEN created_at >= 0 THEN (created_at+28800)/86400*86400-28800 ELSE created_at END AS day,
       coalesce(json_extract(snap,'$.end_reason'),'done') reason,
       1 requests,input_tokens,output_tokens,input_tokens+output_tokens raw_tokens,
       input_tokens+output_tokens+CASE WHEN ctx>input_tokens THEN ctx-input_tokens ELSE 0 END tokens,
       CAST((ctx IS NOT NULL) AS INTEGER) AS reported,CASE WHEN ctx<=input_tokens THEN 0 ELSE ctx-input_tokens END cache,
       CAST(((ctx IS NOT NULL AND input_tokens IS NOT NULL)) AS INTEGER) AS cache_rows,
       rd,CAST((rd IS NOT NULL) AS INTEGER) AS rd_rows,wr,CAST((wr IS NOT NULL) AS INTEGER) AS wr_rows,coalesce(ctx,input_tokens) inputs,
       cost,actual_cost,account_cost,CAST((account_cost IS NOT NULL) AS INTEGER) AS costed,coalesce(ctx,input_tokens)+output_tokens pool_tokens,
       duration_ms,CAST((duration_ms IS NOT NULL AND duration_ms<>0) AS INTEGER) AS duration_samples,
       frt,CAST((frt IS NOT NULL) AS INTEGER) AS frt_samples,CAST((json_extract(snap,'$.tier')='long') AS INTEGER) AS long,
       CASE WHEN json_extract(snap,'$.policy')='balance' THEN actual_cost END wallet,
       CASE WHEN json_extract(snap,'$.policy')='subscription' THEN actual_cost END plans,
       created_at first_at,created_at last_at{filters}
  FROM samples;
