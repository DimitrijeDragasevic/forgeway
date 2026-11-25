-- Not in the sample dump: profile/prepare.sh applies it, the way a dump that predates
-- the source is brought up to it.
CREATE INDEX demo_gadget_price_idx ON demo_gadget (price);
