-- How many timetabled trains stop here. Search lists busy stations first.
ALTER TABLE stations ADD COLUMN trains integer NOT NULL DEFAULT 0;
