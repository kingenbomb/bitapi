-- Pure helpers for the two editions' common parameterized queries.
CREATE FUNCTION round(double precision,integer) RETURNS double precision LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT round($1::numeric,$2)::double precision $$;
CREATE FUNCTION instr(text,text) RETURNS integer LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$ SELECT strpos($1,$2) $$;
CREATE FUNCTION unixepoch() RETURNS bigint LANGUAGE sql STABLE PARALLEL SAFE AS $$ SELECT floor(extract(epoch FROM statement_timestamp()))::bigint $$;
CREATE FUNCTION api_day(bigint) RETURNS text LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$ SELECT to_char(to_timestamp($1+28800) AT TIME ZONE 'UTC','YYYY-MM-DD') $$;
CREATE FUNCTION bool_add(bigint,boolean) RETURNS bigint LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT CASE WHEN $2 IS NULL THEN $1 ELSE coalesce($1,0)+$2::integer END $$;
CREATE AGGREGATE sum(boolean) (SFUNC=bool_add,STYPE=bigint,PARALLEL=safe);
CREATE FUNCTION json_valid(text) RETURNS boolean LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT coalesce(pg_input_is_valid($1,'jsonb'),false) $$;
CREATE FUNCTION json_extract(text,text) RETURNS text LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE v WHEN 'true'::jsonb THEN '1' WHEN 'false'::jsonb THEN '0' ELSE v #>> '{}' END
    FROM (SELECT CASE WHEN bitapi.json_valid($1) THEN $1::jsonb #> string_to_array(substr($2,3),'.') END v) s $$;
CREATE FUNCTION json_extract(jsonb,text) RETURNS text LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT $1 #>> string_to_array(substr($2,3),'.') $$;
CREATE FUNCTION json_type(text,text) RETURNS text LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE jsonb_typeof(v) WHEN 'string' THEN 'text' WHEN 'number' THEN
    CASE WHEN (v #>> '{}') ~ '^-?[0-9]+$' THEN 'integer' ELSE 'real' END ELSE jsonb_typeof(v) END
    FROM (SELECT CASE WHEN bitapi.json_valid($1) THEN $1::jsonb #> string_to_array(substr($2,3),'.') END v) s $$;
CREATE FUNCTION api_each(data text, path text DEFAULT '$') RETURNS TABLE(key text,value text)
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    WITH j AS (SELECT CASE WHEN path='$' THEN data::jsonb ELSE data::jsonb #> string_to_array(substr(path,3),'.') END v)
    SELECT (n-1)::text,x FROM j,jsonb_array_elements_text(CASE WHEN jsonb_typeof(v)='array' THEN v ELSE '[]' END) WITH ORDINALITY a(x,n)
    UNION ALL SELECT a.key,a.value FROM j,jsonb_each_text(CASE WHEN jsonb_typeof(v)='object' THEN v ELSE '{}' END) a $$;
CREATE FUNCTION api_ids(text) RETURNS TABLE(key bigint,value bigint) LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT key::bigint,value::bigint FROM bitapi.api_each($1) $$;
CREATE FUNCTION api_object(text,bigint,text,text,text,bigint) RETURNS text LANGUAGE sql IMMUTABLE AS $$
    SELECT json_build_object($1,$2,$3,$4,$5,$6)::text $$;
CREATE FUNCTION json_array_length(text) RETURNS integer LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT jsonb_array_length($1::jsonb) $$;
CREATE FUNCTION api_set(text,text,jsonb) RETURNS text LANGUAGE sql IMMUTABLE AS $$
    SELECT jsonb_set($1::jsonb,string_to_array(substr($2,3),'.'),coalesce($3,'null'::jsonb),true)::text $$;
CREATE FUNCTION json_patch(data text,patch text) RETURNS text LANGUAGE plpgsql IMMUTABLE STRICT SET search_path=pg_catalog,bitapi,pg_temp AS $$
DECLARE doc jsonb = data::jsonb; item record;
BEGIN
    IF jsonb_typeof(patch::jsonb)<>'object' THEN RETURN patch; END IF;
    IF jsonb_typeof(doc)<>'object' THEN doc='{}'; END IF;
    FOR item IN SELECT * FROM jsonb_each(patch::jsonb) LOOP
        IF item.value='null'::jsonb THEN doc=doc-item.key;
        ELSE doc=jsonb_set(doc,ARRAY[item.key],json_patch(coalesce(doc->item.key,'{}')::text,item.value::text)::jsonb);
        END IF;
    END LOOP;
    RETURN doc::text;
END $$;
CREATE FUNCTION guard_referral() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,bitapi,pg_temp AS $$
BEGIN
    IF EXISTS(SELECT 1 FROM referral_codes WHERE code=upper(to_jsonb(NEW)->>TG_ARGV[0])) THEN
        RAISE EXCEPTION 'reserved referral code' USING ERRCODE='23505';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER reserved_referral_user BEFORE INSERT ON users FOR EACH ROW EXECUTE FUNCTION guard_referral('aff_code');
CREATE TRIGGER reserved_referral_redeem BEFORE INSERT ON redeem_codes FOR EACH ROW EXECUTE FUNCTION guard_referral('code');
