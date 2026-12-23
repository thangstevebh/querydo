create trigger audit after insert on items
begin
  insert into log values (new.id, case when new.qty > 0 then 'in' else 'out' end);
  update stats set n = n + 1;
end;
CREATE TEMP TRIGGER t2 BEFORE DELETE ON items BEGIN SELECT 1; END;
select 3;
