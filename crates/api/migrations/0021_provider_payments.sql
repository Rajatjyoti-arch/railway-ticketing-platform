-- The provider's own payment ID. Empty for the simulator and until one is created.
ALTER TABLE payments ADD COLUMN provider_ref text UNIQUE CHECK (length(provider_ref) BETWEEN 1 AND 255);
