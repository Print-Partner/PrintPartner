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
(source / "backup-metadata.json").write_text(json.dumps(dict(formatVersion=2, scope=dict(kind="full"))))
stamp = "2026-06-10T12:00:00Z"
unit = "ppu_" + "a" * 32
db = sqlite3.connect(source / "print-partner.db")
db.executescript(f"""
CREATE TABLE app_settings(tenant_id,key,value);
INSERT INTO app_settings VALUES('default','schema_version','34'), ('default','github_pat','discard-me'),
('default','printer.fleet','[{{"id":"p1","name":"Bench","model":"Mini","bed_width_mm":"190"}}]');
CREATE TABLE projects(tenant_id,id,name,current_source_revision_id,local_path);
INSERT INTO projects VALUES('default',1,'Workshop clips',7,'/missing/library');
CREATE TABLE source_revisions(id,project_id,snapshot_locator,upstream_revision_key,manifest_digest,synced_at);
INSERT INTO source_revisions VALUES(7,1,'1/revisions/pinned','pin','{sha}','{stamp}');
CREATE TABLE build_profiles(tenant_id,id,name,order_number,special_request,archived_at,accepted_plan_revision_id);
INSERT INTO build_profiles VALUES('default',42,'Tool rail','J-1','Leave clearance',NULL,101);
CREATE TABLE parts(tenant_id,id);
INSERT INTO parts VALUES('default',2);
CREATE TABLE print_progress(tenant_id,part_id,unit_index,completed,assembled);
INSERT INTO print_progress VALUES('default',2,0,1,1),('default',2,1,0,0);
CREATE TABLE plan_revisions(id,input_set_id,accepted_at,profile_id,revision_number);
INSERT INTO plan_revisions VALUES(101,21,'{stamp}',42,1);
CREATE TABLE plan_revision_inputs(input_set_id,source_revision_id,source_id,source_layer,layer_order);
INSERT INTO plan_revision_inputs VALUES(21,7,1,'main',0);
CREATE TABLE plan_revision_parts(id,projection_part_id,part_key,relative_path,filename,source_layer,role_override,role_inferred,filament_custom_hex,quantity_effective,revision_id,included);
INSERT INTO plan_revision_parts VALUES(5,2,'clip','Clip.stl','Clip.stl','main',NULL,'clip','167A6C',2,101,1);
CREATE TABLE plan_revision_required_unit_sets(revision_id,expected_unit_count);
INSERT INTO plan_revision_required_unit_sets VALUES(101,2);
CREATE TABLE plan_revision_required_units(revision_id,revision_part_id,unit_index,required_unit_token);
INSERT INTO plan_revision_required_units VALUES(101,5,0,'{unit}'),(101,5,1,'{unit}2');
CREATE TABLE plan_drafts(id,profile_id,state);
INSERT INTO plan_drafts VALUES(91,42,'open');
CREATE TABLE plan_draft_inputs AS SELECT 91 AS draft_id,* FROM plan_revision_inputs;
CREATE TABLE plan_draft_parts AS SELECT 91 AS draft_id,* FROM plan_revision_parts;
UPDATE plan_draft_parts SET quantity_effective=3;
CREATE TABLE accepted_plate_heads(profile_id,current_revision_id);
INSERT INTO accepted_plate_heads VALUES(42,901);
CREATE TABLE accepted_plate_revisions(id,plan_revision_id,profile_id,revision_number);
INSERT INTO accepted_plate_revisions VALUES(901,101,42,1);
CREATE TABLE accepted_plates(plate_id,printer_name,printer_model,bed_width_um,bed_depth_um,margin_um,ordinal,revision_id);
INSERT INTO accepted_plates VALUES('tray-5','Workshop','Mini',190000,190000,2000,1,901);
CREATE TABLE accepted_plate_units(required_unit_token,x_um,y_um,pinned,revision_id,plate_id,placement);
INSERT INTO accepted_plate_units VALUES('{unit}2',10000,12000,1,901,'tray-5','placed');
CREATE TABLE source_notes(id,profile_id,created_at,title,body_markdown);
INSERT INTO source_notes VALUES(3,42,'{stamp}','Fit','Lightly sand the ends');
""")
db.close()

def pack(name):
    with tarfile.open(root / name, "w:gz") as backup:
        backup.add(source, arcname=".")

pack("good.tar.gz")
db = sqlite3.connect(source / "print-partner.db")
db.execute("UPDATE plan_revision_required_unit_sets SET expected_unit_count=3")
db.commit()
pack("bad-ids.tar.gz")
db.execute("UPDATE plan_revision_required_unit_sets SET expected_unit_count=2")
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
