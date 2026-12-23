create function add_one(n int) returns int as $$
begin
  return n + 1;
end;
$$ language plpgsql;

do $body$
begin
  raise notice 'contains $$ and ;';
end
$body$;

prepare p(int) as select $1 + 1;
execute p(1);
select a$$b from t;
