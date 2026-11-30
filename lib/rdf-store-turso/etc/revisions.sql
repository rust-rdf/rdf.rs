-- This is free and unencumbered software released into the public domain.

-- The schema of a store that keeps revisions, as the `revisions` feature
-- makes it: that of `schema.sql`, with a table of revisions, and each of
-- a statement's rows stamped with the revision that added it and the one
-- that removed it.

CREATE TABLE IF NOT EXISTS "rdf_config" (
    "key" text NOT NULL,
    "val" numeric NOT NULL,
    PRIMARY KEY ("key"),
    CHECK (length("key") > 0)
);

INSERT INTO "rdf_config" ("key", "val") VALUES ('schema', 1);
INSERT INTO "rdf_config" ("key", "val") VALUES ('epoch', 1767225600); -- 2026-01-01T00:00:00Z
INSERT INTO "rdf_config" ("key", "val") VALUES ('revisions', 1);

CREATE TABLE IF NOT EXISTS "rdf_node" (
    "id" integer NOT NULL,
    "kind" integer NOT NULL, -- 0: IRI, 1: blank node, 2: triple term (RDF 1.2)
    "val" text NOT NULL,
    PRIMARY KEY ("id" AUTOINCREMENT),
    UNIQUE ("kind", "val"),
    CHECK ("kind" IN (0, 1, 2)),
    CHECK (length("val") > 0)
);

CREATE TABLE IF NOT EXISTS "rdf_revision" (
    "id" integer NOT NULL,
    "time" integer NOT NULL, -- milliseconds since the epoch << 16 | counter
    "origin" integer REFERENCES "rdf_node"("id"), -- who made it, if known
    PRIMARY KEY ("id" AUTOINCREMENT),
    UNIQUE ("origin", "time")
);

CREATE TABLE IF NOT EXISTS "rdf_triple" (
    "s" integer NOT NULL REFERENCES "rdf_node"("id"),
    "p" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o" integer NOT NULL REFERENCES "rdf_node"("id"),
    "r_from" integer NOT NULL REFERENCES "rdf_revision"("id"), -- added it
    "r_to" integer REFERENCES "rdf_revision"("id"), -- removed it; NULL: it holds
    PRIMARY KEY ("s", "p", "o", "r_from")
); -- WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS "rdf_triple_num" (
    "s" integer NOT NULL REFERENCES "rdf_node"("id"),
    "p" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_dt" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_val" numeric NOT NULL,
    "r_from" integer NOT NULL REFERENCES "rdf_revision"("id"), -- added it
    "r_to" integer REFERENCES "rdf_revision"("id"), -- removed it; NULL: it holds
    PRIMARY KEY ("s", "p", "o_dt", "o_val", "r_from")
); -- WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS "rdf_triple_str" (
    "s" integer NOT NULL REFERENCES "rdf_node"("id"),
    "p" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_dt" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_lang" text NOT NULL DEFAULT '',
    "o_dir" integer NOT NULL DEFAULT 0, -- 0: none, 1: ltr, 2: rtl
    "o_val" text NOT NULL,
    "r_from" integer NOT NULL REFERENCES "rdf_revision"("id"), -- added it
    "r_to" integer REFERENCES "rdf_revision"("id"), -- removed it; NULL: it holds
    PRIMARY KEY ("s", "p", "o_dt", "o_lang", "o_dir", "o_val", "r_from"),
    CHECK ("o_dir" IN (0, 1, 2))
); -- WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS "rdf_quad" (
    "g" integer NOT NULL REFERENCES "rdf_node"("id"),
    "s" integer NOT NULL REFERENCES "rdf_node"("id"),
    "p" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o" integer NOT NULL REFERENCES "rdf_node"("id"),
    "r_from" integer NOT NULL REFERENCES "rdf_revision"("id"), -- added it
    "r_to" integer REFERENCES "rdf_revision"("id"), -- removed it; NULL: it holds
    PRIMARY KEY ("g", "s", "p", "o", "r_from")
); -- WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS "rdf_quad_num" (
    "g" integer NOT NULL REFERENCES "rdf_node"("id"),
    "s" integer NOT NULL REFERENCES "rdf_node"("id"),
    "p" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_dt" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_val" numeric NOT NULL,
    "r_from" integer NOT NULL REFERENCES "rdf_revision"("id"), -- added it
    "r_to" integer REFERENCES "rdf_revision"("id"), -- removed it; NULL: it holds
    PRIMARY KEY ("g", "s", "p", "o_dt", "o_val", "r_from")
); -- WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS "rdf_quad_str" (
    "g" integer NOT NULL REFERENCES "rdf_node"("id"),
    "s" integer NOT NULL REFERENCES "rdf_node"("id"),
    "p" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_dt" integer NOT NULL REFERENCES "rdf_node"("id"),
    "o_lang" text NOT NULL DEFAULT '',
    "o_dir" integer NOT NULL DEFAULT 0, -- 0: none, 1: ltr, 2: rtl
    "o_val" text NOT NULL,
    "r_from" integer NOT NULL REFERENCES "rdf_revision"("id"), -- added it
    "r_to" integer REFERENCES "rdf_revision"("id"), -- removed it; NULL: it holds
    PRIMARY KEY ("g", "s", "p", "o_dt", "o_lang", "o_dir", "o_val", "r_from"),
    CHECK ("o_dir" IN (0, 1, 2))
); -- WITHOUT ROWID;

-- The open rows of each table by statement, which is what reads and writes
-- look up, and the closed ones by the revision that removed them, which is
-- what expunging looks up. A statement may have more than one open row,
-- added by different revisions, so the first index is not unique.

CREATE INDEX IF NOT EXISTS "rdf_triple_open" ON "rdf_triple" ("s", "p", "o") WHERE "r_to" IS NULL;
CREATE INDEX IF NOT EXISTS "rdf_triple_closed" ON "rdf_triple" ("r_to") WHERE "r_to" IS NOT NULL;
CREATE INDEX IF NOT EXISTS "rdf_triple_str_open" ON "rdf_triple_str" ("s", "p", "o_dt", "o_lang", "o_dir", "o_val") WHERE "r_to" IS NULL;
CREATE INDEX IF NOT EXISTS "rdf_triple_str_closed" ON "rdf_triple_str" ("r_to") WHERE "r_to" IS NOT NULL;
CREATE INDEX IF NOT EXISTS "rdf_triple_num_open" ON "rdf_triple_num" ("s", "p", "o_dt", "o_val") WHERE "r_to" IS NULL;
CREATE INDEX IF NOT EXISTS "rdf_triple_num_closed" ON "rdf_triple_num" ("r_to") WHERE "r_to" IS NOT NULL;
CREATE INDEX IF NOT EXISTS "rdf_quad_open" ON "rdf_quad" ("g", "s", "p", "o") WHERE "r_to" IS NULL;
CREATE INDEX IF NOT EXISTS "rdf_quad_closed" ON "rdf_quad" ("r_to") WHERE "r_to" IS NOT NULL;
CREATE INDEX IF NOT EXISTS "rdf_quad_str_open" ON "rdf_quad_str" ("g", "s", "p", "o_dt", "o_lang", "o_dir", "o_val") WHERE "r_to" IS NULL;
CREATE INDEX IF NOT EXISTS "rdf_quad_str_closed" ON "rdf_quad_str" ("r_to") WHERE "r_to" IS NOT NULL;
CREATE INDEX IF NOT EXISTS "rdf_quad_num_open" ON "rdf_quad_num" ("g", "s", "p", "o_dt", "o_val") WHERE "r_to" IS NULL;
CREATE INDEX IF NOT EXISTS "rdf_quad_num_closed" ON "rdf_quad_num" ("r_to") WHERE "r_to" IS NOT NULL;
