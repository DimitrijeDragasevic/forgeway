-- Creates the visitor account in the restored copy. psql variables set by the harness:
-- :'visitor_id', :'visitor_login', :'visitor_secret_hash'.
INSERT INTO demo_member (id, login, pass_digest) VALUES (:'visitor_id', :'visitor_login', :'visitor_secret_hash');
