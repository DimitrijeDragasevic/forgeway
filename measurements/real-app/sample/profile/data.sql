-- The sample database. The harness loads it into a scratch cluster inside the VM and
-- dumps it with pg_dump -Fc, so the sample is restored the same way as a real dump.
CREATE EXTENSION IF NOT EXISTS citext;
CREATE TABLE demo_member (
  id text PRIMARY KEY,
  login text NOT NULL UNIQUE,
  pass_digest text NOT NULL,
  since timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE demo_visit (
  token text PRIMARY KEY,
  member text NOT NULL REFERENCES demo_member(id) ON DELETE CASCADE,
  ends timestamptz NOT NULL
);
CREATE SEQUENCE demo_gadget_serial;
CREATE TABLE demo_gadget (
  id integer PRIMARY KEY DEFAULT nextval('demo_gadget_serial'),
  title text NOT NULL,
  kind text NOT NULL,
  price numeric(12,2) NOT NULL CHECK (price > 0),
  blurb text NOT NULL,
  touched timestamptz
);
CREATE INDEX demo_gadget_kind_idx ON demo_gadget (kind);
CREATE INDEX demo_gadget_title_ci_idx ON demo_gadget ((title::citext));
CREATE VIEW demo_gadget_cheap AS SELECT id, title, price FROM demo_gadget WHERE price < 100;
CREATE FUNCTION demo_touch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.touched := now();
  RETURN NEW;
END $$;
CREATE TRIGGER demo_gadget_touch BEFORE UPDATE ON demo_gadget FOR EACH ROW EXECUTE FUNCTION demo_touch();
INSERT INTO demo_gadget (title, kind, price, blurb)
SELECT 'gadget ' || substr(md5(g::text), 1, 10),
       'kind ' || (g % 37),
       ((g * 7919) % 500000) / 100.0 + 1,
       repeat(md5((g * 31)::text), 8)
FROM generate_series(1, 200000) AS g;
-- The migrations this dump has: app/migrations/0001_base.sql with its sha256. The
-- source's 0002 is not applied, so the schema check finds it and prepare.sh applies it.
-- Each record takes the time it was written, so every prepared copy differs from the
-- others in this table's clock column, and only there.
CREATE TABLE demo_ledger (
  script text PRIMARY KEY,
  digest text NOT NULL,
  recorded_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
INSERT INTO demo_ledger (script, digest) VALUES
  ('0001_base.sql', 'f899d58af7ac03b982649db7062fc24d5dff84ee826a90852115a67514996770');
