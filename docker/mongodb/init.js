// Users of the test stack, made once when the volume is empty. Fixed test values, for these
// containers only: `qd` writes any database but manages no users, `qd_read` reads `qd_test`.
const admin = db.getSiblingDB("admin");
admin.createUser({
  user: "qd",
  pwd: "qd_test",
  roles: ["readWriteAnyDatabase", "dbAdminAnyDatabase"],
});
admin.createUser({
  user: "qd_read",
  pwd: "qd_test",
  roles: [{ role: "read", db: "qd_test" }],
});
