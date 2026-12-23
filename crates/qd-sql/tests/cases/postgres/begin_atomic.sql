create or replace function total(a int, b int) returns int
language sql
begin atomic
  select case when a > b then a else b end;
  select a + b;
end;
create procedure log_it(msg text)
begin atomic
  insert into log values (msg);
end;
begin;
update accounts set balance = balance - 1 where id = 1;
commit;
