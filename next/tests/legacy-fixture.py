"""Disposable inputs with the persisted fields used by the prior application."""
import hashlib
import json
from pathlib import Path
import sqlite3
import sys
import tarfile

root = Path(sys.argv[1])
source = root / "stopped"
models = source / "repos/1/revisions/pinned"
models.mkdir(parents=True)
clip = models / "Clip.stl"
clip.write_bytes(b"solid clip\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 3 0 0\nvertex 0 4 1\nendloop\nendfacet\nendsolid clip\n")
sha = hashlib.sha256(clip.read_bytes()).hexdigest()
index = models / ".printpartner-source-snapshot.json"
index.write_text(json.dumps(dict(version=1, upstreamRevisionKey="pin", manifestDigest=sha,
    files=[dict(path=clip.name, sha256=sha, sizeBytes=clip.stat().st_size)], selection=dict(omittedFiles=[]))))
stamp = "2026-06-10T12:00:00Z"
meta = source / "backup-metadata.json"
roots = "repos sources exports thumbs covers assistant-domain manifests custom_filaments.json kit-catalog.json kit-catalog.yaml path-hints.yaml".split()
metadata = dict(version="2", formatVersion=2, appVersion="test", createdAt=stamp, scope=dict(kind="full",includedRoots=roots))
meta.write_text(json.dumps(metadata))
(source / "custom_filaments.json").write_text(json.dumps(dict(filaments=[dict(id="custom-1",hex="#125964")])))
unit = "ppu_" + "a" * 31
db = sqlite3.connect(source / "print-partner.db")
db.executescript(f"""
CREATE TABLE app_settings(tenant_id,key,value);
INSERT INTO app_settings VALUES('default','schema_version','34'), ('default','github_pat','discard-me'),
('default','printer.fleet','[{{"id":"p1","name":"Bench","model":"Mini","bed_width_mm":"190.5"}}]');
CREATE TABLE projects(tenant_id,id,name,current_source_revision_id,local_path);
INSERT INTO projects VALUES('default',1,'Workshop clips',7,'/missing/library');
CREATE TABLE source_revisions(id,project_id,snapshot_locator,upstream_revision_key,manifest_digest,synced_at);
INSERT INTO source_revisions VALUES(7,1,'1/revisions/pinned','pin','{sha}','{stamp}');
CREATE TABLE build_profiles(tenant_id,id,name,order_number,special_request,archived_at,accepted_plan_revision_id);
INSERT INTO build_profiles VALUES('default',42,'Tool rail','J-1','Leave clearance',NULL,101);
CREATE TABLE parts(tenant_id,id,profile_id,filament_color_id,filament_custom_hex);
INSERT INTO parts VALUES('default',2,42,'custom-1',NULL);
CREATE TABLE print_progress(tenant_id,part_id,unit_index,completed,assembled);
INSERT INTO print_progress VALUES('default',2,0,1,1),('default',2,1,0,0);
CREATE TABLE plan_revisions(id,input_set_id,accepted_at,profile_id,revision_number);
INSERT INTO plan_revisions VALUES(101,21,'{stamp}',42,1);
CREATE TABLE plan_revision_inputs(input_set_id,source_revision_id,source_id,source_layer,layer_order);
INSERT INTO plan_revision_inputs VALUES(21,7,1,'main',0);
CREATE TABLE plan_revision_parts(id,projection_part_id,part_key,relative_path,filename,source_layer,role_override,role_inferred,filament_custom_hex,quantity_effective,revision_id,included);
INSERT INTO plan_revision_parts VALUES(5,2,'clip','Clip.stl','Clip.stl','main',NULL,'clip','167A6C',2,101,1);
INSERT INTO plan_revision_parts VALUES(6,NULL,'removed','Else.stl','Else.stl','main',NULL,'clip',NULL,1,101,0);
CREATE TABLE plan_revision_required_unit_sets(revision_id,expected_unit_count);
INSERT INTO plan_revision_required_unit_sets VALUES(101,3);
CREATE TABLE plan_revision_required_units(revision_id,revision_part_id,unit_index,required_unit_token);
INSERT INTO plan_revision_required_units VALUES(101,5,0,'{unit}1'),(101,5,1,'{unit}2'),(101,6,0,'{unit}3');
CREATE TABLE plan_drafts(id,profile_id,state);
INSERT INTO plan_drafts VALUES(91,42,'open');
CREATE TABLE plan_draft_inputs AS SELECT 91 AS draft_id,* FROM plan_revision_inputs;
CREATE TABLE plan_draft_parts AS SELECT 91 AS draft_id,* FROM plan_revision_parts;
UPDATE plan_draft_parts SET quantity_effective=3;
CREATE TABLE accepted_plate_heads(profile_id,current_revision_id);
INSERT INTO accepted_plate_heads VALUES(42,901);
CREATE TABLE accepted_plate_revisions(id,plan_revision_id,profile_id,revision_number,expected_plate_count,expected_unit_count);
INSERT INTO accepted_plate_revisions VALUES(901,101,42,1,1,2);
CREATE TABLE accepted_plates(plate_id,printer_name,printer_model,bed_width_um,bed_depth_um,margin_um,ordinal,revision_id,printer_id);
INSERT INTO accepted_plates VALUES('tray-5','Workshop','Mini',190000,190000,1000,1,901,'p1');
CREATE TABLE accepted_plate_units(required_unit_token,x_um,y_um,pinned,revision_id,plate_id,placement,width_um,depth_um);
INSERT INTO accepted_plate_units VALUES('{unit}2',10000,12000,1,901,'tray-5','manual',3000,4000),('{unit}1',14000,12000,0,901,'tray-5','auto',4000,3000);
CREATE TABLE print_jobs(profile_id,at,filename);
INSERT INTO print_jobs VALUES(42,'{stamp}',NULL);
CREATE TABLE print_job_parts(profile_id,at,match_key,unit_index,result);
INSERT INTO print_job_parts VALUES(42,'{stamp}',NULL,0,'confirmed'),(49,'{stamp}',NULL,0,'confirmed');
CREATE TABLE source_notes(id,profile_id,created_at,title,body_markdown);
INSERT INTO source_notes VALUES(3,42,'{stamp}','Fit','Lightly sand the ends');
""")
db.close()

def pack(name):
    with tarfile.open(root / name, "w:gz") as backup:
        backup.add(source, arcname=".")

pack("good.tar.gz")
(root/"trailing.tar.gz").write_bytes((root/"good.tar.gz").read_bytes()+b"unexpected")
journal = source/"print-partner.db-journal"
journal.write_bytes(b"incomplete")
pack("journal.tar.gz")
journal.unlink()
meta.write_text(json.dumps(dict(metadata,scope=dict(kind="full",includedRoots=["repos"]))))
pack("scope.tar.gz")
meta.write_text(json.dumps(dict(version="1",formatVersion=1,appVersion="test",createdAt=stamp)))
pack("v1.tar.gz")
with tarfile.open(root/"db-only.tar.gz","w:gz") as backup:
    for path in (meta, source/"print-partner.db"):
        backup.add(path,arcname=path.name)
meta.write_text(json.dumps(metadata))
db = sqlite3.connect(source / "print-partner.db")
db.execute("UPDATE plan_revision_inputs SET source_id=2")
db.commit()
pack("wrong-project.tar.gz")
db.execute("UPDATE plan_revision_inputs SET source_id=1,source_revision_id=NULL")
db.commit()
pack("unpinned.tar.gz")
db.executescript(f"""
ALTER TABLE plan_revision_parts ADD COLUMN artifact_digest TEXT;
UPDATE plan_revision_parts SET artifact_digest='sha256:{sha}' WHERE id=5;
""")
pack("matched-hash.tar.gz")
db.execute("UPDATE plan_revision_inputs SET source_revision_id=7")
db.execute("UPDATE accepted_plate_revisions SET expected_unit_count=3")
db.commit()
pack("plate-count.tar.gz")
db.execute("UPDATE accepted_plate_revisions SET expected_unit_count=2")
db.execute("UPDATE plan_revision_required_unit_sets SET expected_unit_count=4")
db.commit()
pack("bad-ids.tar.gz")
db.execute("UPDATE plan_revision_required_unit_sets SET expected_unit_count=3")
db.commit()
db.close()
saved = clip.read_bytes()
clip.write_bytes(saved[::-1])
pack("changed.tar.gz")
clip.unlink()
pack("missing.tar.gz")
clip.write_bytes(saved)
db = sqlite3.connect(root / "next.sqlite3")
db.execute("PRAGMA user_version=999")
db.close()
