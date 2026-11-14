-- Grouping version per project, with history, and the v1 → v2 transition (docs/adr/0035).
--
--   project_grouping_versions : every choice of a project's grouping version, newest last. The
--                               current version is the newest row; a project without a row uses
--                               the binary's default (`fingerprint::GROUPING_VERSION`, 2): every new
--                               installation and every new project starts at v2.
--   error_events.grouping_version : the version the event was grouped with. Reprocessing (a late
--                               artifact, a demoted native wrapper) groups it again with the SAME
--                               version, so a version switch never moves old events. NULL with a
--                               fingerprint = grouped before this migration = version 1.
--   issues.predecessor_id     : a v2 issue split from the v1 issue the same event would have
--                               joined. The v1 issue keeps its history; the split issue inherits
--                               its state (no second "new issue" alert for an open issue, a
--                               recurrence of a resolved one is a regression).

CREATE TABLE project_grouping_versions (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  seq         bigint GENERATED ALWAYS AS IDENTITY,
  version     int NOT NULL CHECK (version >= 1),
  set_at      timestamptz NOT NULL DEFAULT now(),
  -- Who chose it: `migration 0029`, an API key's actor, a dashboard user.
  set_by      text NOT NULL,
  reason      text NOT NULL DEFAULT '',
  PRIMARY KEY (project_id, seq),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE project_grouping_versions ENABLE ROW LEVEL SECURITY;
ALTER TABLE project_grouping_versions FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON project_grouping_versions
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT ON project_grouping_versions TO argus_app;

-- Projects that already have computed (v1) issues stay at v1 until someone switches them; a
-- project without issues starts at v2 like a new one.
INSERT INTO project_grouping_versions (tenant_id, project_id, version, set_by, reason)
SELECT p.tenant_id, p.id, 1, 'migration 0029', 'existing project: its issues were grouped with version 1'
FROM projects p
WHERE EXISTS (SELECT 1 FROM issues i WHERE i.project_id = p.id AND i.grouping_version = 1);

ALTER TABLE error_events ADD COLUMN grouping_version int;

ALTER TABLE issues ADD COLUMN predecessor_id uuid REFERENCES issues (id) ON DELETE SET NULL;
CREATE INDEX issues_predecessor ON issues (predecessor_id) WHERE predecessor_id IS NOT NULL;
