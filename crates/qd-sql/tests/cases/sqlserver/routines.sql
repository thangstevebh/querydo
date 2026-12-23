CREATE PROCEDURE dbo.add_item @qty int AS
BEGIN
  SET NOCOUNT ON;
  INSERT INTO items (qty) VALUES (@qty);
  SELECT SCOPE_IDENTITY();
END
GO
create or alter function dbo.twice (@n int) returns int as begin return @n * 2; end
GO
ALTER VIEW dbo.big AS SELECT id FROM items WHERE qty > 10;
GO
CREATE TABLE t (a int); CREATE INDEX i ON t (a);
EXEC dbo.add_item 3;
