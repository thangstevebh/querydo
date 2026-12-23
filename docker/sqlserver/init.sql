-- Runs on every start of the test SQL Server (start.sh); each part checks before it makes.
IF DB_ID(N'qd_test') IS NULL
    CREATE DATABASE qd_test;
GO
-- A simple password needs CHECK_POLICY = OFF. Like the qd user of PostgreSQL, qd may do anything,
-- so tests can make logins and databases of their own.
IF SUSER_ID(N'qd') IS NULL
    CREATE LOGIN qd WITH PASSWORD = N'qd_test', CHECK_POLICY = OFF, DEFAULT_DATABASE = qd_test;
GO
IF IS_SRVROLEMEMBER(N'sysadmin', N'qd') = 0
    ALTER SERVER ROLE sysadmin ADD MEMBER qd;
GO
-- Opt-in row versions: a test session that observes another session's transaction reads at
-- SNAPSHOT, where READ COMMITTED would wait for that transaction's locks. Other sessions keep
-- the default.
IF (SELECT snapshot_isolation_state FROM sys.databases WHERE name = N'qd_test') = 0
    ALTER DATABASE qd_test SET ALLOW_SNAPSHOT_ISOLATION ON;
GO
