-- A worker settles only payments its own provider holds. Otherwise a simulated
-- worker could confirm card payments while a deployment switches over.
ALTER TABLE payments ADD COLUMN provider text NOT NULL DEFAULT 'simulated'
    CHECK (provider IN ('simulated','stripe'));
