DELIMITER //
CREATE PROCEDURE add_user(IN name VARCHAR(50))
BEGIN
  INSERT INTO users (name) VALUES (name);
  SELECT LAST_INSERT_ID();
END//
DELIMITER ;
CALL add_user('a;b');
delimiter $$
create function one() returns int deterministic
begin
  return 1;
end$$
delimiter ;
select one();
